#![cfg(windows)]

use super::*;
use crate::scan::worker_path;
use daily_parsers::{
    contract::{ParseRequest, ParserBackend, ParserLimits},
    discovery::build_source_version,
    pdf_wire::PdfNegativeKind,
};
use std::{
    collections::BTreeSet,
    os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
    os::windows::process::CommandExt,
    time::UNIX_EPOCH,
};
use windows_sys::Win32::{
    Foundation::{SetLastError, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
    System::{
        JobObjects::IsProcessInJob,
        Threading::{OpenProcess, WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_SYNCHRONIZE},
    },
};

#[test]
fn locates_pdf_worker_profile_in_both_cargo_test_layouts() {
    let profile = Path::new("target/x86_64-pc-windows-msvc/release");
    for relative in ["deps/test.exe", "build/ai-daily-report/abc/out/test.exe"] {
        assert_eq!(
            worker_path::cargo_profile_dir(&profile.join(relative)),
            profile
        );
    }
}

fn test_client(path: PathBuf) -> PdfClient {
    use daily_parsers::settings::{ReportMode, ScannerSettings};
    let profile = crate::scan::config::normalize_scanner_settings(
        &ScannerSettings::default(),
        ReportMode::Daily,
    )
    .unwrap();
    PdfClient::new(path, &profile, Arc::default())
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

#[test]
fn worker_reuses_one_process_and_background_startup_adds_no_console_windows() {
    let baseline = visible_console_windows();
    let worker_path = worker_path::pdf_worker();
    let identity =
        pdf_worker_identity(&worker_path).expect("build the PDF worker and stage the DLL");
    assert_eq!(identity.pdfium_sha256, pinned_pdfium_sha256());
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/pdf_classifier/error_corrupt_01.pdf");
    let metadata = fixture.metadata().unwrap();
    let mtime = metadata
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap();
    let request = InspectAndExtract::new(
        ParseRequest {
            file_path: fixture.to_string_lossy().into_owned(),
            file_type: ".pdf".into(),
            backend: ParserBackend::RustPdfiumV3,
            remaining_timeout_ms: 10_000,
            max_file_size_bytes: 1024 * 1024,
            expected_source_version: build_source_version(mtime.as_nanos(), metadata.len()),
            parser_limits: ParserLimits::Pdf {
                max_pages: 2,
                excerpt_max_chars: 500,
                selected_pages: None,
            },
        },
        2,
        "pdf_text_presence_v2".into(),
        true,
    );
    let mut recycled = test_client(worker_path.clone());
    recycled.limits.max_requests = 1;
    let first = recycled.check(deadline()).unwrap().pid;
    recycled
        .inspect_and_extract(&request, deadline(), &mut false)
        .unwrap();
    assert_ne!(recycled.check(deadline()).unwrap().pid, first);
    assert_eq!(recycled.business_requests_sent(), 1);

    recycled.limits.idle_ttl = Duration::from_secs(1);
    let running = recycled.running.as_mut().unwrap();
    let before_idle = running.1.pid;
    running.0.last_activity -= recycled.limits.idle_ttl;
    assert_ne!(recycled.check(deadline()).unwrap().pid, before_idle);

    recycled.limits.max_requests = 128;
    recycled.limits.memory_bytes = 1;
    let before_memory = recycled.running.as_ref().unwrap().1.pid;
    let running = &recycled.running.as_ref().unwrap().0;
    assert!(running.over_memory(recycled.limits.memory_bytes));
    assert_ne!(recycled.check(deadline()).unwrap().pid, before_memory);
    drop(recycled);

    for _ in 0..20 {
        let mut client = test_client(worker_path.clone());
        let hello = client.check(deadline()).unwrap();
        assert_eq!(client.business_requests_sent(), 0);
        let process = &client.running.as_ref().unwrap().0;
        let handle = process
            .child
            .as_ref()
            .unwrap()
            .as_handle()
            .try_clone_to_owned()
            .unwrap();
        let mut contained = 0;
        assert_ne!(
            unsafe {
                IsProcessInJob(
                    handle.as_raw_handle(),
                    process.job.as_ref().unwrap().as_raw_handle(),
                    &mut contained,
                )
            },
            0
        );
        assert_ne!(contained, 0);
        for _ in 0..2 {
            let response = client
                .inspect_and_extract(&request, deadline(), &mut false)
                .unwrap();
            assert_eq!(response.native_document_opens, 1);
            assert_eq!(response.negative_kind(), Some(PdfNegativeKind::InvalidPdf));
        }
        assert_eq!(client.business_requests_sent(), 2);
        assert_eq!(client.check(deadline()).unwrap().pid, hello.pid);
        assert!(visible_console_windows().is_subset(&baseline));
        drop(client);
        assert_terminated(&handle);
    }
}

#[test]
fn wait_for_partial_reply_timeout_and_worker_exit_are_distinct() {
    let mut timed = fake_worker("Start-Sleep -Seconds 30");
    let handle = timed.child().as_handle().try_clone_to_owned().unwrap();
    let short = Instant::now() + Duration::from_millis(250);
    let mut submitted = false;
    assert!(matches!(
        timed.exchange(0, PdfCommand::Hello, short, &mut submitted),
        Err(PdfClientError::Timeout)
    ));
    assert!(submitted);
    drop(timed);
    assert_terminated(&handle);

    let partial = fake_worker(
        "$out = [Console]::OpenStandardOutput(); $bytes = [byte[]](8,0,0,0,123); \
             $out.Write($bytes,0,$bytes.Length); $out.Flush()",
    );
    assert!(matches!(
        partial.exchange(0, PdfCommand::Hello, deadline(), &mut false),
        Err(PdfClientError::Protocol(_))
    ));
    let exited = fake_worker("exit 71");
    assert!(matches!(
        exited.exchange(0, PdfCommand::Hello, deadline(), &mut false),
        Err(PdfClientError::WorkerExited)
    ));
}

#[test]
fn operating_system_reaps_worker_when_parent_exits_without_dropping_client() {
    const PID_FILE: &str = "AIDR_PDF_TEST_PARENT_PID_FILE";
    if let Some(pid_file) = std::env::var_os(PID_FILE) {
        let mut client = test_client(worker_path::pdf_worker());
        let hello = client.check(deadline()).unwrap();
        std::fs::write(pid_file, hello.pid.to_string()).unwrap();
        std::process::exit(0);
    }
    let temp = tempfile::tempdir().unwrap();
    let pid_file = temp.path().join("worker.pid");
    assert!(Command::new(std::env::current_exe().unwrap())
            .creation_flags(CREATE_NO_WINDOW)
            .env(PID_FILE, &pid_file)
            .args(["--exact", "scan::pdf::tests::operating_system_reaps_worker_when_parent_exits_without_dropping_client"])
            .status().unwrap().success());
    let worker_pid = std::fs::read_to_string(pid_file)
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, worker_pid) };
    if raw.is_null() {
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(ERROR_INVALID_PARAMETER as i32)
        );
    } else {
        assert_terminated(&unsafe { OwnedHandle::from_raw_handle(raw) });
    }
}

fn fake_worker(action: &str) -> PdfProcess {
    // Consume the request before emitting a truncated answer or exiting.
    let script = format!(
        "$in = [Console]::OpenStandardInput(); $header = New-Object byte[] 4; \
             for ($i = 0; $i -lt 4; $i++) {{ $header[$i] = $in.ReadByte() }}; \
             $len = [BitConverter]::ToInt32($header, 0); \
             for ($i = 0; $i -lt $len; $i++) {{ $null = $in.ReadByte() }}; {action}"
    );
    let program = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut command = Command::new(program);
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &script,
    ]);
    PdfProcess::spawn(command, Arc::default()).unwrap()
}

fn assert_terminated(handle: &OwnedHandle) {
    assert_eq!(
        unsafe { WaitForSingleObject(handle.as_raw_handle(), 5000) },
        WAIT_OBJECT_0
    );
}

fn visible_console_windows() -> BTreeSet<isize> {
    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(
            callback: unsafe extern "system" fn(isize, isize) -> i32,
            state: isize,
        ) -> i32;
        fn IsWindowVisible(window: isize) -> i32;
        fn GetClassNameW(window: isize, buffer: *mut u16, count: i32) -> i32;
    }
    unsafe extern "system" fn visit(window: isize, state: isize) -> i32 {
        let mut name = [0u16; 64];
        let count = unsafe { GetClassNameW(window, name.as_mut_ptr(), name.len() as i32) };
        if count > 0
            && unsafe { IsWindowVisible(window) } != 0
            && name[..count as usize]
                .iter()
                .copied()
                .eq("ConsoleWindowClass".encode_utf16())
        {
            unsafe { &mut *(state as *mut BTreeSet<isize>) }.insert(window);
        }
        1
    }
    let mut windows = BTreeSet::new();
    // On an empty Win32 desktop (zero top-level windows), EnumWindows returns 0
    // without setting a Win32 error.
    unsafe { SetLastError(0) };
    if unsafe { EnumWindows(visit, (&raw mut windows) as isize) } == 0 {
        let error = io::Error::last_os_error();
        assert_eq!(error.raw_os_error(), Some(0), "EnumWindows failed: {error}");
    }
    windows
}
