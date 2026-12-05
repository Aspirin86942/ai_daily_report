//! Replay a saved response in isolation, optionally staging it for the publisher.
//! The source database and snapshots are read-only. Transport uses saved responses only.
use ai_daily_report::{
    config::AppConfig,
    infra::json::fingerprint,
    model::{
        transport::{HttpResponse, ModelTransport, TransportFailure},
        ModelRunner,
    },
    processing_cache::snapshots_dir,
    publish::Publisher,
    reports::personal::{body_chars, StatementKind},
    run::personal::PersonalInput,
    snapshots::{digest, SnapshotStore},
    store::{StagedReport, Store},
};
use chrono::Utc;
use clap::Parser;
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Parser)]
struct Args {
    #[arg(long)]
    config_dir: PathBuf,
    #[arg(long)]
    call_id: i64,
    /// Stage a report in this new directory for the candidate's repair-output command.
    #[arg(long)]
    stage_root: Option<PathBuf>,
}

struct SavedResponse {
    responses: BTreeMap<Vec<u8>, Vec<u8>>,
}
impl ModelTransport for SavedResponse {
    fn send(&self, body: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
        let response = self
            .responses
            .get(body)
            .ok_or(TransportFailure::Configuration)?;
        Ok(HttpResponse {
            status: 200,
            retry_after: None,
            body: response.clone(),
        })
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let config = AppConfig::load(&std::env::current_dir()?, Some(&args.config_dir))?;
    let database = Connection::open_with_flags(
        config.paths.db_dir.join("reports.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (input_path, input_hash, response_path, response_hash): (String, String, String, String) = database.query_row(
        "SELECT r.snapshot_path,r.snapshot_sha256,c.response_path,c.response_sha256 FROM report_model_calls c JOIN report_runs r ON r.run_id=c.run_id WHERE c.call_id=?",
        [args.call_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
    let snapshots_root = snapshots_dir(&config.paths.data_dir);
    let input_bytes = fs::read(snapshots_root.join(input_path))?;
    let response_bytes = fs::read(snapshots_root.join(response_path))?;
    if digest(&input_bytes) != input_hash || digest(&response_bytes) != response_hash {
        return Err("saved input or response hash mismatch".into());
    }
    let input: PersonalInput = serde_json::from_slice(&input_bytes)?;
    let plan = input.plan.as_ref().ok_or("frozen plan missing")?;
    input.selection.validate()?;
    let temporary = tempfile::tempdir()?;
    let (root, run_kind) = match args.stage_root.as_deref() {
        Some(root) => {
            fs::create_dir(root)?;
            (root, "report")
        }
        None => (temporary.path(), "preview"),
    };
    let now = Utc::now();
    let store = Store::open(&root.join("db/reports.sqlite3"), now)?;
    let snapshots = SnapshotStore::new(snapshots_dir(&root.join("data")), 16 * 1024 * 1024)?;
    let id = &input.context.run_id;
    store.create_personal(&input.context, run_kind, id, None, now)?;
    let saved = snapshots.put_bytes(id, "personal-input", &input_bytes)?;
    store.prepare(id, &saved, &input.input_fingerprint, &[], now)?;
    let mut responses = BTreeMap::new();
    let compaction_plan = matches!(plan.target["summary_prompt_version"].as_u64(), Some(4 | 6));
    if compaction_plan {
        let mut statement = database.prepare(
            "SELECT request_path,request_sha256,response_path,response_sha256 FROM report_model_calls WHERE run_id=? AND status='succeeded' ORDER BY call_id",
        )?;
        for row in statement.query_map([id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })? {
            let (request_path, request_hash, response_path, response_hash) = row?;
            let request = fs::read(snapshots_root.join(request_path))?;
            let response = fs::read(snapshots_root.join(response_path))?;
            if digest(&request) != request_hash || digest(&response) != response_hash {
                return Err("saved compaction request or response hash mismatch".into());
            }
            responses.insert(request, response);
        }
    } else {
        responses.insert(plan.bytes()?, response_bytes);
    }
    let transport = SavedResponse { responses };
    let started = Instant::now();
    let runner = ModelRunner {
        store: &store,
        snapshots: &snapshots,
        transport: &transport,
        llm: &config.llm,
        allow_new_calls: true,
        run_id: id,
        started_at: now,
        started,
        deadline: started + Duration::from_secs(30),
    };
    let output = ai_daily_report::model::personal::generate(&runner, plan)?;
    let omitted = output.omitted;
    let mut report = input.report(&config.report.root_alias, Some(Ok(output)));
    let initial_items = report.items.len();
    let body = input.render_output(&mut report)?;
    if report.items.is_empty() {
        return Err("saved response has no publishable items".into());
    }
    if args.stage_root.is_some() {
        let publisher = Publisher::new(&root.join("reports"), &store)?;
        let path = publisher.output_path(&report.date)?;
        let value = serde_json::to_value(&report)?;
        store.stage_report(
            id,
            &StagedReport {
                report: &value,
                markdown: &body,
                output_path: path.to_str().ok_or("invalid replay output path")?,
                publication_fingerprint: &fingerprint(&json!({
                    "input": input.input_fingerprint, "report": value, "template": input.template,
                }))?,
            },
            now,
        )?;
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "status":"passed", "call_id":args.call_id, "production_read_only":true,
            "remote_model_calls":0, "isolated_fixture_calls":store.calls(id)?.len(),
            "input_sha256":input_hash, "response_sha256":response_hash,
            "initial_items":initial_items, "publishable_items":report.items.len(),
            "omitted_items":omitted, "body_chars":body_chars(&report.items),
            "uncertain_items":report.items.iter().filter(|i| i.statement_kind == StatementKind::Uncertain).count(),
            "output_bytes":body.len(), "output_sha256":digest(body.as_bytes()),
            "attachment_sha256":report.evidence_attachment.as_ref().map(|a| &a.sha256),
            "sources":report.sources.len(),
            "references":report.evidence.values().map(Vec::len).sum::<usize>(),
        }))?
    );
    Ok(())
}
