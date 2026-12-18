<#
.SYNOPSIS
    Runs a signing command, OPENDIVE_SIGN's, on one file.

.DESCRIPTION
    {file} in the command stands for the file's path. The path is passed as a
    variable and never pasted into the command's text, so none of its
    characters ($, `, ', spaces, parentheses) is read as PowerShell: "{file}",
    '{file}' and a bare {file} are each the path, as one argument. Within a
    longer double-quoted string ("/f:{file}") it is the path too; within a
    longer single-quoted one it would stay the variable's name, so quote such
    an argument with double quotes.

    Exits with the command's exit code. A cmdlet that fails stops it with the
    cmdlet's error.

.EXAMPLE
    scripts\sign-hook.ps1 -Command 'signtool sign /fd SHA256 /a "{file}"' -File C:\out\opendive.exe
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Command,
    [Parameter(Mandatory = $true)][string]$File
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# A native command's exit code is read below, never thrown (PowerShell 7.3+).
$PSNativeCommandUseErrorActionPreference = $false

if (-not $Command.Contains('{file}')) {
    throw 'the signing command must say where the file goes: {file}'
}

$OpenDiveSignFile = $File
# Quoted or bare, the placeholder becomes a reference to the variable (the
# replacement text is single-quoted, so it is not expanded here).
$text = $Command.Replace("'{file}'", '$OpenDiveSignFile')
$text = $text.Replace('"{file}"', '$OpenDiveSignFile')
$text = $text.Replace('{file}', '$OpenDiveSignFile')

$global:LASTEXITCODE = 0
Invoke-Expression $text
exit $LASTEXITCODE
