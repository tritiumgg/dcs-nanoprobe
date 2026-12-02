# Mission file probe, Windows side: another process tries to change the .miz
# DCS is running. Run over SSH with the profile as the argument:
#   powershell -NoProfile -File external.ps1 <profile> <case>
# case: copy     overwrite np-shell.miz in place with np-mf-b.miz
#       replace  write np-shell.tmp, then try every way to put it in place of
#                np-shell.miz: Move-Item -Force, `move /Y`, File.Replace,
#                renaming np-shell.miz away, and deleting it
param([string]$Profile, [string]$Case)
$d = Join-Path $Profile 'nanoprobe\dev\missions\'
if ($Case -eq 'copy') {
  try { [IO.File]::Copy($d + 'np-mf-b.miz', $d + 'np-shell.miz', $true); 'copy ok' } catch { 'copy failed: ' + $_.Exception.Message }
} elseif ($Case -eq 'replace') {
  Copy-Item ($d + 'np-mf-b.miz') ($d + 'np-shell.tmp') -Force
  try { Move-Item -LiteralPath ($d + 'np-shell.tmp') -Destination ($d + 'np-shell.miz') -Force -ErrorAction Stop; 'move-item ok' } catch { 'move-item failed: ' + $_.Exception.Message }
  cmd /c move /Y "$($d)np-shell.tmp" "$($d)np-shell.miz" 2>&1
  try { [IO.File]::Replace($d + 'np-shell.tmp', $d + 'np-shell.miz', $d + 'np-shell.bak'); 'replace ok' } catch { 'replace failed: ' + $_.Exception.Message }
  try { [IO.File]::Move($d + 'np-shell.miz', $d + 'np-shell.old'); 'rename-away ok' } catch { 'rename-away failed: ' + $_.Exception.Message }
  try { [IO.File]::Delete($d + 'np-shell.miz'); 'delete ok' } catch { 'delete failed: ' + $_.Exception.Message }
  Remove-Item -LiteralPath ($d + 'np-shell.tmp') -ErrorAction SilentlyContinue
} else {
  throw "unknown case $Case"
}
'match ' + ((Get-FileHash ($d + 'np-shell.miz')).Hash -eq (Get-FileHash ($d + 'np-mf-b.miz')).Hash)
