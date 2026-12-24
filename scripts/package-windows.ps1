<#
.SYNOPSIS
    Builds deskmage for Windows and packs it into a zip.

.DESCRIPTION
    Output goes to target\package\deskmage-<version>-windows-<arch>.zip. It holds
    deskmage.exe and the licences in one folder: unzip it anywhere, and put the
    folder on PATH.

    Every build is the same build. Its dependencies are --locked, and its target
    directory is separate from development builds. The binary carries no debug
    information, and no path of the home folder or of the checkout (checked, on
    every binary packaged, built here or given with -Bin). Paths under
    CARGO_HOME are allowed when it is outside the home folder, as CI sets it:
    cl, unlike gcc and clang, cannot rewrite the paths C code records.

    Signing is a hook. Set DESKMAGE_SIGN to a command that signs one file, with
    {file} where its path goes. For example, with a code-signing certificate in
    the certificate store:

        $env:DESKMAGE_SIGN = 'signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /a "{file}"'

    The command runs in PowerShell, so a cmdlet works too (sign-hook.ps1 runs
    it). The path is passed as a variable, never pasted into the command, so no
    character of it is read as PowerShell. Afterwards the signature must check
    out (Get-AuthenticodeSignature says Valid). Without DESKMAGE_SIGN the binary
    is unsigned, and SmartScreen warns the first time it runs.

.PARAMETER Bin
    Package this deskmage.exe instead of building one. It must be this version's
    deskmage, built for Windows.

.EXAMPLE
    scripts\package-windows.ps1
#>
[CmdletBinding()]
param(
    [string]$Bin
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# A native command's exit code is read below, never thrown (PowerShell 7.3+).
$PSNativeCommandUseErrorActionPreference = $false

function Die([string]$Message) {
    [Console]::Error.WriteLine("package-windows: $Message")
    exit 1
}

function Step([string]$Message) {
    Write-Host ''
    Write-Host "==> $Message"
}

# The libraries that a program (its bytes) needs to start: the names in its
# import table. Names elsewhere in it mean nothing: deskmage itself looks for
# the C++ runtime, which llama.cpp needs.
function Get-Import([byte[]]$Bytes) {
    $u16 = { param($At) [BitConverter]::ToUInt16($Bytes, $At) }
    $u32 = { param($At) [BitConverter]::ToUInt32($Bytes, $At) }
    $pe = & $u32 0x3C
    $optional = $pe + 24
    $sections = $optional + (& $u16 ($pe + 20))
    $afterSections = $sections + 40 * (& $u16 ($pe + 6))
    # The import table is the second of the data directories.
    $directories = $optional + $(if ((& $u16 $optional) -eq 0x20B) { 112 } else { 96 })
    # Where an address in the running program is in its file.
    $inFile = {
        param($Address)
        for ($s = $sections; $s -lt $afterSections; $s += 40) {
            $start = & $u32 ($s + 12)
            if ($Address -ge $start -and $Address -lt $start + (& $u32 ($s + 16))) {
                return $Address - $start + (& $u32 ($s + 20))
            }
        }
        throw "no section holds the address $Address"
    }
    $entry = & $inFile (& $u32 ($directories + 8))
    while ($name = & $u32 ($entry + 12)) {
        $at = & $inFile $name
        $end = [Array]::IndexOf($Bytes, [byte]0, $at)
        [System.Text.Encoding]::ASCII.GetString($Bytes, $at, $end - $at)
        $entry += 20
    }
}

# PowerShell 5.1 runs only on Windows; 6 and later say where they run.
if ($PSVersionTable.PSVersion.Major -ge 6 -and -not $IsWindows) {
    Die 'this builds for Windows; run it on Windows'
}

$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

$Version = $null
$inPackage = $false
foreach ($line in Get-Content (Join-Path $Root 'Cargo.toml')) {
    if ($line -match '^\[workspace\.package\]') { $inPackage = $true; continue }
    if ($line -match '^\[') { $inPackage = $false }
    if ($inPackage -and $line -match '^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
        break
    }
}
if (-not $Version) { Die 'no [workspace.package] version in Cargo.toml' }

$Commit = 'unknown'
if (Get-Command git -ErrorAction SilentlyContinue) {
    # Windows PowerShell 5.1 turns a native command's redirected stderr into
    # errors, which 'Stop' makes fatal; git's answer is in its exit code.
    $ErrorActionPreference = 'Continue'
    $head = git rev-parse --short=12 HEAD 2>$null
    if ($LASTEXITCODE -eq 0 -and $head) {
        $Commit = "$head".Trim()
        git diff --quiet HEAD 2>$null
        if ($LASTEXITCODE -ne 0) { $Commit = "$Commit-dirty" }
    }
    $ErrorActionPreference = 'Stop'
}

$Arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'aarch64' } else { 'x86_64' }
$Out = Join-Path $Root 'target\package'
New-Item -ItemType Directory -Force -Path $Out | Out-Null

$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $HOME '.rustup' }

# ------------------------------------------------------------------ build
if ($Bin) {
    Step "packaging $Bin (not built here)"
    if (-not (Test-Path -LiteralPath $Bin -PathType Leaf)) { Die "$Bin is not a file" }
    # A full path: .NET reads files from its own current folder, not this one.
    $Bin = (Resolve-Path -LiteralPath $Bin).ProviderPath
} else {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { Die 'cargo not found' }
    Step "building deskmage $Version ($Commit) for $Arch"
    $env:CARGO_TARGET_DIR = Join-Path $Out 'cargo'
    # aws-lc-sys (under rustls) links its prebuilt assembly, so NASM is not needed.
    if (-not $env:AWS_LC_SYS_PREBUILT_NASM) { $env:AWS_LC_SYS_PREBUILT_NASM = '1' }
    # The C runtime is linked in: VCRUNTIME140.dll is not part of Windows.
    # Paths in panic messages are rewritten (the last matching prefix wins). With
    # no debug information there is no PDB, and so no PDB path in the binary.
    $env:CARGO_ENCODED_RUSTFLAGS = @(
        '-Ctarget-feature=+crt-static',
        "--remap-path-prefix=$HOME=/home",
        "--remap-path-prefix=$cargoHome=/cargo",
        "--remap-path-prefix=$rustupHome=/rustup",
        "--remap-path-prefix=$Root=/deskmage"
    ) -join [char]0x1f
    Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    $env:CARGO_PROFILE_RELEASE_DEBUG = 'false'
    $env:CARGO_PROFILE_RELEASE_STRIP = 'symbols'
    cargo build --release --locked -p deskmage-cli --bin deskmage
    if ($LASTEXITCODE -ne 0) { Die 'cargo build failed' }
    $Bin = Join-Path $env:CARGO_TARGET_DIR 'release\deskmage.exe'
    if (-not (Test-Path -LiteralPath $Bin -PathType Leaf)) { Die "cargo did not produce $Bin" }
}

# Every binary packaged, built here or not: none may name the home folder or
# the checkout. Latin-1 maps each byte to one character, so a path stored as
# text is found.
$bytes = [System.IO.File]::ReadAllBytes($Bin)
$text = [System.Text.Encoding]::GetEncoding(28591).GetString($bytes)
foreach ($path in @($HOME, $Root)) {
    $at = $text.IndexOf($path, [StringComparison]::OrdinalIgnoreCase)
    if ($at -ge 0) {
        $end = $text.IndexOf([char]0, $at)
        if ($end -lt 0 -or $end - $at -gt 300) { $end = [math]::Min($text.Length, $at + 300) }
        $found = $text.Substring($at, $end - $at)
        [Console]::Error.WriteLine("  $found")
        # gcc and clang rewrite the paths C code records; cl cannot, and
        # aws-lc (under rustls) names its own source files.
        if ($found.StartsWith($cargoHome, [StringComparison]::OrdinalIgnoreCase)) {
            Die ("the binary names a file under $cargoHome (above), so it would publish that path. " +
                'The C compiler recorded it, and cl cannot rewrite such paths. Build with the ' +
                "crates in a folder outside your own, e.g. `$env:CARGO_HOME = 'C:\cargo'")
        }
        Die "the binary holds a build-machine path, $path (above); it would publish it"
    }
}

# A Windows without the Visual C++ runtime must run it too.
$needs = @(Get-Import $bytes)
if ($needs -notcontains 'kernel32.dll') { Die "cannot read which libraries $Bin needs" }
$missing = @($needs -match '^(vcruntime|msvcp)\d')
if ($missing) {
    Die "the binary needs $($missing -join ' and '), which Windows does not come with (build it with +crt-static)"
}

Step 'checking that the binary runs'
$said = & $Bin version
if ($LASTEXITCODE -ne 0) { Die 'the binary does not run' }
if (-not ("$said".StartsWith("deskmage $Version "))) { Die "the binary is not deskmage ${Version}: $said" }
$doctor = (& $Bin doctor --json) -join "`n"
if ($LASTEXITCODE -ne 0) { Die 'deskmage doctor failed' }
if (-not $doctor.Contains("`"$Version`"")) { Die "the doctor does not report version $Version" }
Write-Host $said

# ------------------------------------------------------------------ folder
$Name = "deskmage-$Version-windows-$Arch"
$Stage = Join-Path $Out $Name
if (Test-Path -LiteralPath $Stage) { Remove-Item -Recurse -Force -LiteralPath $Stage }
New-Item -ItemType Directory -Path $Stage | Out-Null
$Exe = Join-Path $Stage 'deskmage.exe'
Copy-Item -LiteralPath $Bin -Destination $Exe
foreach ($f in 'LICENSE-MIT', 'LICENSE-APACHE', 'THIRD-PARTY-NOTICES.md') {
    Copy-Item -LiteralPath (Join-Path $Root $f) -Destination $Stage
}
$notices = Join-Path $Stage 'THIRD-PARTY-NOTICES.md'
if (-not (Select-String -LiteralPath $notices -SimpleMatch -Quiet -Pattern 'based in part on the work of the Independent JPEG Group')) {
    Die 'the IJG notice is missing'
}

# ------------------------------------------------------------------ sign
if ($env:DESKMAGE_SIGN) {
    Step 'signing'
    if (-not $env:DESKMAGE_SIGN.Contains('{file}')) { Die 'DESKMAGE_SIGN must say where the file goes: {file}' }
    # The path goes in as a variable, never as text of the command: a $, ` or '
    # in it is not PowerShell (sign-hook.ps1).
    try {
        & (Join-Path $PSScriptRoot 'sign-hook.ps1') -Command $env:DESKMAGE_SIGN -File $Exe
    } catch {
        Die "the signing command failed: $_"
    }
    if ($LASTEXITCODE -ne 0) { Die "the signing command failed (exit $LASTEXITCODE)" }
    $sig = Get-AuthenticodeSignature -LiteralPath $Exe
    if ($sig.Status -ne 'Valid') { Die "the signature is $($sig.Status): $($sig.StatusMessage)" }
    $Signed = "by $($sig.SignerCertificate.Subject)"
    $said = & $Exe version
    if ($LASTEXITCODE -ne 0) { Die 'the signed binary does not run' }
} else {
    Step 'not signing (set DESKMAGE_SIGN to sign: SmartScreen warns about unsigned downloads)'
    $Signed = 'no'
}

# ------------------------------------------------------------------ zip
Step 'making the zip'
$Zip = Join-Path $Out "$Name.zip"
if (Test-Path -LiteralPath $Zip) { Remove-Item -Force -LiteralPath $Zip }
Compress-Archive -Path $Stage -DestinationPath $Zip
Remove-Item -Recurse -Force -LiteralPath $Stage

Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [System.IO.Compression.ZipFile]::OpenRead($Zip)
try {
    # Windows PowerShell 5.1 writes `\` in entry names, PowerShell 7 writes `/`.
    $entries = @($archive.Entries | ForEach-Object { $_.FullName.Replace('\', '/') })
} finally {
    $archive.Dispose()
}
foreach ($f in 'deskmage.exe', 'LICENSE-MIT', 'LICENSE-APACHE', 'THIRD-PARTY-NOTICES.md') {
    if ($entries -notcontains "$Name/$f") { Die "the zip is missing $f" }
}

# ------------------------------------------------------------------ report
$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Zip).Hash.ToLowerInvariant()
$size = [math]::Round((Get-Item -LiteralPath $Zip).Length / 1MB, 1)
Step 'done'
Write-Host "zip:     $Zip ($size MB)"
Write-Host "sha256:  $hash"
Write-Host "signed:  $Signed"
Write-Host "install: unzip it, and put the $Name folder on your PATH"
