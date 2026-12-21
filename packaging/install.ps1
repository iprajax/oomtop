# oomtop installer for Windows — downloads a release .zip archive, verifies its SHA-256 against the
# release's SHA256SUMS, and installs oomtop.exe into ~/.local/bin (no Administrator rights required).
#
#   powershell -ExecutionPolicy ByPass -c "irm https://github.com/iprajax/oomtop/releases/latest/download/install.ps1 | iex"
#
# Environment: OOMTOP_VERSION, OOMTOP_INSTALL_DIR, OOMTOP_REPO (owner/name), OOMTOP_BASE_URL (https:// or file://).
[CmdletBinding()]
param(
    [string]$Version = $env:OOMTOP_VERSION,
    [string]$To = $env:OOMTOP_INSTALL_DIR,
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"

$Repo = if ($env:OOMTOP_REPO) { $env:OOMTOP_REPO } else { "iprajax/oomtop" }
$Dest = if ($To) { $To } else { Join-Path $HOME ".local\bin" }
$BaseUrl = $env:OOMTOP_BASE_URL

function Write-Oomtop([string]$Msg) {
    [Console]::Error.WriteLine("oomtop-install: $Msg")
}

function Fail-Oomtop([string]$Msg) {
    Write-Oomtop "error: $Msg"
    exit 1
}

$ArchRaw = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
$Target = switch -Regex ($ArchRaw) {
    "^(AMD64|x86_64)$" { "x86_64-pc-windows-msvc" }
    "^(ARM64|aarch64)$" { "aarch64-pc-windows-msvc" }
    default { Fail-Oomtop "unsupported architecture: $ArchRaw (x86_64 and aarch64 are published)" }
}

if (-not $Version) {
    $LatestUrl = "https://github.com/$Repo/releases/latest"
    $Req = [System.Net.HttpWebRequest]::Create($LatestUrl)
    $Req.AllowAutoRedirect = $true
    $Resp = $Req.GetResponse()
    $Effective = $Resp.ResponseUri.AbsoluteUri
    $Resp.Close()
    if ($Effective -notmatch "/tag/(v[0-9][^\s/]+)$") {
        Fail-Oomtop "could not resolve the latest release of $Repo"
    }
    $Tag = $Matches[1]
} else {
    $Clean = $Version -replace "^v", ""
    $Tag = "v$Clean"
}

if ($Tag -notmatch "^v[0-9]+\.[0-9]+\.[0-9]+") {
    Fail-Oomtop "unexpected release tag: $Tag"
}

$VerNum = $Tag -replace "^v", ""
$Archive = "oomtop-$VerNum-$Target.zip"
$BaseRoot = if ($BaseUrl) { $BaseUrl.TrimEnd("/") } else { "https://github.com/$Repo/releases/download" }
$Base = "$BaseRoot/$Tag"

if ($Base -notmatch "^(https://|file://)") {
    Fail-Oomtop "refusing to download over a non-HTTPS URL: $Base"
}

Write-Oomtop "installing oomtop $VerNum ($Target) into $Dest"
if ($DryRun) {
    Write-Oomtop "would download $Base/$Archive and $Base/SHA256SUMS"
    exit 0
}

$Tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("oomtop-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $Tmp | Out-Null

function Fetch-Oomtop([string]$Url, [string]$OutFile) {
    if ($Url.StartsWith("file://")) {
        $LocalPath = ([System.Uri]$Url).LocalPath
        Copy-Item -LiteralPath $LocalPath -Destination $OutFile -Force
    } else {
        Invoke-WebRequest -Uri $Url -OutFile $OutFile -UseBasicParsing
    }
}

try {
    $SumsPath = Join-Path $Tmp "SHA256SUMS"
    $ZipPath = Join-Path $Tmp $Archive
    Fetch-Oomtop "$Base/SHA256SUMS" $SumsPath
    Fetch-Oomtop "$Base/$Archive" $ZipPath

    $Expected = $null
    foreach ($Line in Get-Content -LiteralPath $SumsPath) {
        $Parts = ($Line.Trim() -split "\s+", 2)
        if ($Parts.Count -eq 2) {
            $Name = $Parts[1].TrimStart("*")
            if ($Name -eq $Archive) {
                $Expected = $Parts[0].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $Expected) {
        Fail-Oomtop "$Archive is not listed in SHA256SUMS"
    }

    $Actual = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Expected -ne $Actual) {
        Fail-Oomtop "checksum mismatch for $Archive (expected $Expected, got $Actual); nothing installed"
    }
    Write-Oomtop "checksum ok ($Actual)"

    $ExtractDir = Join-Path $Tmp "extract"
    Expand-Archive -LiteralPath $ZipPath -DestinationPath $ExtractDir -Force
    $Src = Join-Path $ExtractDir "oomtop-$VerNum-$Target\oomtop.exe"
    if (-not (Test-Path -LiteralPath $Src)) {
        Fail-Oomtop "archive does not contain oomtop-$VerNum-$Target\oomtop.exe"
    }

    New-Item -ItemType Directory -Force -Path $Dest | Out-Null
    $OutExe = Join-Path $Dest "oomtop.exe"
    Copy-Item -LiteralPath $Src -Destination $OutExe -Force
    Write-Oomtop "installed $OutExe"

    $PathEntries = ($env:PATH -split ";") | ForEach-Object { $_.TrimEnd("\") }
    if ($PathEntries -notcontains $Dest.TrimEnd("\")) {
        Write-Oomtop "note: $Dest is not on your PATH; add it with: `$env:PATH = `"$Dest;`$env:PATH`""
    }
    Write-Oomtop "next: oomtop doctor   ·   MCP: claude mcp add oomtop -- oomtop mcp"
} finally {
    Remove-Item -LiteralPath $Tmp -Recurse -Force -ErrorAction SilentlyContinue
}
