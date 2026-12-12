[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$BundleDirectory,
    [Parameter(Mandatory=$true)][string]$OutputDirectory
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$scripts = Join-Path (Split-Path -Parent $PSScriptRoot) 'scripts'
. (Join-Path $scripts 'release_common.ps1')
$source = (Resolve-Path -LiteralPath $BundleDirectory).Path
$root = [IO.Path]::GetFullPath($OutputDirectory)
Assert-ReleaseLocalPath $root
if ((Test-Path -LiteralPath $root) -or $root.StartsWith($source.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Use a fresh output directory outside the bundle'
}
New-Item -ItemType Directory -Path $root -ErrorAction Stop | Out-Null
$candidate = Join-Path $root 'candidate'
Copy-Item -LiteralPath $source -Destination $candidate -Recurse
$manifestPath = Join-Path $candidate 'manifest.json'
$manifestText = [IO.File]::ReadAllText($manifestPath)
$utf8 = [Text.UTF8Encoding]::new($false)
$checks = 0
$verified = (& (Join-Path $candidate 'scripts/verify_windows_release.ps1') -BundleDirectory $candidate | Out-String) | ConvertFrom-Json
if ($verified.status -cne 'verified' -or $verified.files -lt 1) { throw 'Packaged verifier did not verify the baseline bundle' }

function Assert-Rejected([scriptblock]$Action, [string]$Expected) {
    $message = ''
    try { & $Action | Out-Null } catch { $message = $_.Exception.Message }
    if ($message -notlike $Expected) { throw "Expected '$Expected', received '$message'" }
    $script:checks++
}
function Update-TestManifest([string]$RelativePath) {
    $manifest = $manifestText | ConvertFrom-Json
    $file = Get-Item -LiteralPath (Join-Path $candidate $RelativePath)
    $entry = $manifest.files | Where-Object path -ceq $RelativePath
    $entry.size = $file.Length
    $entry.sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText($manifestPath, ($manifest | ConvertTo-Json -Depth 30), $utf8)
}

$fixture = Join-Path $root 'target-check'
$fixtureScripts = Join-Path $fixture 'scripts'
$fixtureRust = Join-Path $fixture 'rust'
[IO.Directory]::CreateDirectory($fixtureScripts) | Out-Null
[IO.Directory]::CreateDirectory($fixtureRust) | Out-Null
foreach ($name in @('build_windows_release.ps1', 'release_common.ps1')) {
    Copy-Item -LiteralPath (Join-Path $scripts $name) -Destination $fixtureScripts
}
$prepare = Join-Path $fixtureScripts 'prepare_rust_dependencies.ps1'
[IO.File]::WriteAllText($prepare, "throw 'Unexpected dependency preparation'", $utf8)
$target = ($manifestText | ConvertFrom-Json).target
$output = Join-Path $fixture 'bundle'
foreach ($invalid in @(@{target='aarch64-pc-windows-msvc'}, @{target=$target.ToUpperInvariant()}, @{target=@($target)}, @{})) {
    [IO.File]::WriteAllText((Join-Path $fixtureRust 'build-inputs.json'), ($invalid | ConvertTo-Json), $utf8)
    Assert-Rejected {
        function Invoke-WebRequest { throw 'Unexpected download' }
        function Invoke-TestCargo { throw 'Unexpected Cargo invocation' }
        & (Join-Path $fixtureScripts 'build_windows_release.ps1') -OutputDirectory $output -ReleaseVersion 'test' -Cargo 'Invoke-TestCargo'
    } 'Unsupported Windows release target'
    if (Test-Path -LiteralPath $output) { throw 'Unsupported target produced a release directory' }
}

# Both the manifest and directory omit the file: the verifier must know it is required.
$required = @('scripts/health_notify.ps1', 'ai-daily-pdf-worker.exe', 'templates/daily_render_template.md')
$hasOcrModels = Test-Path -LiteralPath (Join-Path $candidate 'ocr-models')
if ($hasOcrModels) { $required += 'ocr-models/rec.mnn' }
foreach ($relative in $required) {
    $manifest = $manifestText | ConvertFrom-Json
    $manifest.files = @($manifest.files | Where-Object path -cne $relative)
    [IO.File]::WriteAllText($manifestPath, ($manifest | ConvertTo-Json -Depth 30), $utf8)
    $file = Join-Path $candidate $relative
    [IO.File]::Delete($file)
    Assert-Rejected { Test-RustReleaseBundle $candidate } "Manifest omits required file: $relative"
    [IO.File]::Copy((Join-Path $source $relative), $file)
}

# Rehash each changed payload to exercise identity checks beyond the file manifest.
if ($hasOcrModels) {
    $relative = 'ocr-models/dict.txt'
    $file = Join-Path $candidate $relative
    [IO.File]::AppendAllText($file, 'changed', $utf8)
    Update-TestManifest $relative
    Assert-Rejected { Test-RustReleaseBundle $candidate } 'Pinned OCR model hash mismatch: dict.txt'
    [IO.File]::Copy((Join-Path $source $relative), $file, $true)
}
$manifest = $manifestText | ConvertFrom-Json
$manifest.parser_content_identity = '0' * 64
[IO.File]::WriteAllText($manifestPath, ($manifest | ConvertTo-Json -Depth 30), $utf8)
Assert-Rejected { Test-RustReleaseBundle $candidate } 'Release build identity mismatch'
[IO.File]::WriteAllText($manifestPath, $manifestText, $utf8)

$relative = 'templates/daily_prompt.md'
$file = Join-Path $candidate $relative
[IO.File]::AppendAllText($file, 'changed', $utf8)
Update-TestManifest $relative
Assert-Rejected { Test-RustReleaseBundle $candidate } '*TEMPLATE_BUILD_MISMATCH*daily_prompt.md*'
[IO.File]::Copy((Join-Path $source $relative), $file, $true)
[IO.File]::WriteAllText($manifestPath, $manifestText, $utf8)

$runner = Join-Path $root 'no-matching-test.ps1'
[IO.File]::WriteAllText($runner, 'exit 0', $utf8)
$results = Join-Path $root 'missing-evidence'
Assert-Rejected { & (Join-Path $scripts 'accept_windows_bundle.ps1') -BundleDirectory $candidate -Harness $runner -OutputDirectory $results } 'Missing acceptance result:*'
if (Test-Path -LiteralPath (Join-Path $results 'acceptance.json')) { throw 'Missing case evidence produced a passing summary' }
$cache = Join-Path $root 'pdfium-download'
foreach ($fault in @('interrupted', 'corrupt')) {
    $expected = if ($fault -eq 'interrupted') { 'Injected download interruption' } else { 'Downloaded PDFium archive SHA-256 mismatch' }
    Assert-Rejected {
        function Invoke-WebRequest {
            param($Uri, $OutFile, [switch]$UseBasicParsing)
            [IO.File]::WriteAllText($OutFile, 'partial archive')
            if ($fault -eq 'interrupted') { throw 'Injected download interruption' }
        }
        & (Join-Path $scripts 'prepare_rust_dependencies.ps1') -Destination $cache
    } $expected
    if (@(Get-ChildItem -LiteralPath $cache -File -Force).Count) { throw 'A failed PDFium download poisoned the cache' }
}
[ordered]@{status='passed'; checks=$checks; bundle=$source} | ConvertTo-Json
