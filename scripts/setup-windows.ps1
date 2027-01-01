# Download, verify and run the Peramban Web installer for the current user.
# The installer adds the WebView2 Runtime when Windows does not have it.
$ErrorActionPreference = 'Stop'
$Base = 'https://github.com/adisaputra10/peramban/releases/latest/download'
$Name = 'PerambanWeb-Setup.exe'
$Tmp = Join-Path $env:TEMP "peramban-web-$([guid]::NewGuid())"
New-Item -ItemType Directory -Path $Tmp | Out-Null
try {
  $Setup = Join-Path $Tmp $Name
  $Sums = Join-Path $Tmp 'SHA256SUMS'
  Write-Host 'Downloading Peramban Web...'
  Invoke-WebRequest -UseBasicParsing -Uri "$Base/$Name" -OutFile $Setup
  Invoke-WebRequest -UseBasicParsing -Uri "$Base/SHA256SUMS" -OutFile $Sums
  $expected = ((Get-Content $Sums | Where-Object { $_ -like "*$Name" }) -split '\s+')[0]
  $actual = (Get-FileHash $Setup -Algorithm SHA256).Hash
  if (-not $expected -or $actual -ne $expected) { throw 'The download is damaged: its SHA-256 does not match.' }
  $p = Start-Process $Setup -ArgumentList '/SILENT' -PassThru -Wait
  if ($p.ExitCode -ne 0) { throw "Setup stopped with code $($p.ExitCode)" }
  Write-Host 'Peramban Web is installed. Open it from the Start menu.'
} finally {
  Remove-Item $Tmp -Recurse -Force -ErrorAction SilentlyContinue
}
