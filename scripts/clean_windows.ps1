$ErrorActionPreference = 'Stop'
if (Get-Service -Name npcap,npf -ErrorAction SilentlyContinue) { throw "Active or installed capture service" }
$roots = @("$env:WINDIR\System32", "$env:WINDIR\SysWOW64", "$env:WINDIR\System32\Npcap", "$env:WINDIR\SysWOW64\Npcap", "$env:WINDIR\System32\drivers", (Get-Location).Path)
$roots += ($env:PATH -split ';' | Where-Object { $_ })
foreach ($root in $roots) {
  foreach ($file in @('packet.dll','wpcap.dll','npcap.sys','npf.sys')) {
    if (Test-Path -LiteralPath (Join-Path $root.Trim('"') $file)) { throw "Capture DLL or driver present: $file" }
  }
}
Write-Output 'No Npcap/NPF service, DLL or driver in system, search or application paths'
