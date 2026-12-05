param([string]$Destination = '')
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
. (Join-Path $PSScriptRoot 'release_common.ps1')
$repository = Split-Path -Parent $PSScriptRoot
if (-not $Destination) { $Destination = Join-Path $repository 'rust/target/pdfium' }
$destinationPath = [IO.Path]::GetFullPath($Destination)
$manifest = Get-Content -LiteralPath (Join-Path $repository 'rust/build-inputs.json') -Raw -Encoding UTF8 | ConvertFrom-Json
$archive = Join-Path $destinationPath 'pdfium-win-x64.tgz'
$library = Join-Path $destinationPath 'bin/pdfium.dll'
New-Item -ItemType Directory -Path $destinationPath -Force | Out-Null
if (-not (Test-Path -LiteralPath $archive)) {
    $download = Join-Path $destinationPath ([guid]::NewGuid().ToString('N') + '.download')
    try {
        Invoke-WebRequest -UseBasicParsing -Uri $manifest.pdfium.archive_url -OutFile $download
        if ((Get-LowerSha256 $download) -cne $manifest.pdfium.archive_sha256) { throw 'Downloaded PDFium archive SHA-256 mismatch' }
        try { [IO.File]::Move($download, $archive) } catch [IO.IOException] {
            # Another preparer may have published its verified download first.
            if (-not (Test-Path -LiteralPath $archive -PathType Leaf)) { throw }
        }
    } finally {
        [IO.File]::Delete($download)
    }
}
if ((Get-LowerSha256 $archive) -cne $manifest.pdfium.archive_sha256) {
    throw 'PDFium archive SHA-256 mismatch; remove the incorrect archive explicitly before retrying.'
}
if (-not (Test-Path -LiteralPath $library)) {
    & tar -xzf $archive -C $destinationPath
    if ($LASTEXITCODE -ne 0) { throw 'PDFium extraction failed' }
}
if ((Get-LowerSha256 $library) -cne $manifest.pdfium.dll_sha256) {
    throw 'PDFium DLL SHA-256 mismatch'
}
foreach ($license in $manifest.pdfium.archive_license_paths) {
    if (-not (Test-Path -LiteralPath (Join-Path $destinationPath $license))) { throw "PDFium license missing: $license" }
}
Write-Output (Join-Path $destinationPath 'bin')
