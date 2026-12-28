# Disposable GitHub runner only. Install the actual NSIS package.
$ErrorActionPreference = "Stop"
$installer = @(Get-ChildItem target/desktop/artifacts -Filter '*.exe' -File)
if ($installer.Count -ne 1) { throw "Expected one NSIS installer" }
$dest = Join-Path $env:RUNNER_TEMP 'Murmur Windows Test'
# NSIS requires /D to be the last argument, without quotes even with spaces.
$proc = Start-Process -FilePath $installer[0].FullName -ArgumentList "/S /D=$dest" -Wait -PassThru
if ($proc.ExitCode -ne 0) { throw "Installer returned $($proc.ExitCode)" }
$launcher = Join-Path $dest 'bin\murmur-desktop.exe'
if (!(Test-Path -LiteralPath $launcher -PathType Leaf)) { throw "Missing launcher" }
$roots = [Environment]::GetFolderPath('CommonPrograms'), [Environment]::GetFolderPath('Programs')
$shell = New-Object -ComObject WScript.Shell
$matchesLauncher = Get-ChildItem -Path $roots -Recurse -Filter 'Murmur.lnk' |
    Where-Object { $shell.CreateShortcut($_.FullName).TargetPath -eq $launcher }
if (!$matchesLauncher) { throw "Start menu shortcut does not target the desktop launcher" }
python packaging/smoke.py (Join-Path $dest bin)
if ($LASTEXITCODE -ne 0) { throw "Windows package check failed" }
