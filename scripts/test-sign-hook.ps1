<#
.SYNOPSIS
    Tests sign-hook.ps1, which runs OPENDIVE_SIGN, with a path PowerShell
    would act on if it were pasted into the command.

.DESCRIPTION
    The file to sign sits in a folder whose name holds $, `, ', spaces, ; and &
    and two subexpressions that would make files if they ran. Each form of
    the placeholder must reach the command as that exact path, a native
    command (certutil) must read that file, the command's exit code must come
    back, and nothing in the name may run. CI runs it under PowerShell 7 and
    Windows PowerShell 5.1.
#>
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$hook = Join-Path $PSScriptRoot 'sign-hook.ps1'
$base = Join-Path ([IO.Path]::GetTempPath()) ('opendive-sign-' + [guid]::NewGuid().ToString('N'))
$name = 'test-$dir''1 `$(Set-Content -Path canary -Value x) $(New-Item canary2) ; & x'
$folder = Join-Path $base $name
[void][IO.Directory]::CreateDirectory($folder)
$file = Join-Path $folder 'opendive.exe'
[IO.File]::WriteAllText($file, 'not a program')
$record = Join-Path $base 'signed.txt'
$checks = 0

function Check([bool]$Ok, [string]$What) {
    if (-not $Ok) { throw "sign hook: $What" }
    $script:checks++
}

Push-Location -LiteralPath $base
try {
    # What the command was given, for each way of writing the placeholder.
    $forms = @(
        @('"{file}"', $file),
        @("'{file}'", $file),
        @('{file}', $file),
        @('"<{file}>"', "<$file>")
    )
    foreach ($form in $forms) {
        if (Test-Path -LiteralPath $record) { Remove-Item -LiteralPath $record }
        $command = "[IO.File]::WriteAllText('$record', $($form[0]))"
        & $hook -Command $command -File $file
        Check ($LASTEXITCODE -eq 0) "$($form[0]): exit $LASTEXITCODE"
        $got = [IO.File]::ReadAllText($record)
        Check ($got -ceq $form[1]) "$($form[0]) gave the command $got, not $($form[1])"
    }

    # A native command, as signtool is: it must read that very file.
    $want = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash
    $said = (& $hook -Command 'certutil -hashfile "{file}" SHA256' -File $file) -join "`n"
    Check ($LASTEXITCODE -eq 0) "certutil could not read the file (exit $LASTEXITCODE): $said"
    Check ($said.Replace(' ', '').ToUpperInvariant().Contains($want)) "certutil hashed another file: $said"

    # The command's exit code is the hook's.
    & $hook -Command '$null = {file}; cmd /c exit 3' -File $file
    Check ($LASTEXITCODE -eq 3) "a failing command's exit code was lost ($LASTEXITCODE)"

    # A command with no place for the file is refused.
    $refused = $false
    try { & $hook -Command 'Write-Output unsigned' -File $file } catch { $refused = $true }
    Check $refused 'a command without {file} ran'

    # Nothing in the folder's name ran.
    foreach ($canary in 'canary', 'canary2') {
        Check (-not (Test-Path -LiteralPath (Join-Path $base $canary))) "the path's $canary subexpression ran"
    }
} finally {
    Pop-Location
    Remove-Item -LiteralPath $base -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Host "sign hook: $checks checks passed ($($PSVersionTable.PSEdition) $($PSVersionTable.PSVersion))"
