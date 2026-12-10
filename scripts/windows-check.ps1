# Check that a packed `oreyard` works on Windows: unpack it, list a (pretend) server, back up
# its world, change the world, put the backup back, and delete the server.
#
#   scripts\windows-check.ps1 dist\oreyard-v0.1.0-windows-x86_64.zip
param([Parameter(Mandatory)] [string] $Package)
$ErrorActionPreference = 'Stop'

$work = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid())
New-Item -ItemType Directory $work | Out-Null
$env:OREYARD_HOME = "$work\home"
try {
    Expand-Archive $Package $work
    $oreyard = (Get-ChildItem -Recurse $work -Filter oreyard.exe).FullName
    function Oreyard { & $oreyard @args; if ($LASTEXITCODE -ne 0) { throw "oreyard $args failed" } }

    $server = "$env:OREYARD_HOME\servers\test"
    New-Item -ItemType Directory "$server\world" | Out-Null
    Set-Content -Encoding ascii "$server\oreyard.toml" @'
type = "paper"
version = "26.3"
memory_mb = 2048
java = 25
'@
    Set-Content -Encoding ascii "$server\world\level.dat" before
    Oreyard --version
    if (-not ((Oreyard list) -match 'test')) { throw 'the server is not in the list' }
    Oreyard backup test
    Set-Content -Encoding ascii "$server\world\level.dat" after
    Oreyard restore test (Get-ChildItem "$env:OREYARD_HOME\backups\test")[0].Name --yes
    if ((Get-Content "$server\world\level.dat") -ne 'before') { throw 'the world did not come back' }
    Oreyard delete test --with-backups --yes
    if (Test-Path $server) { throw 'the server is still there' }
    'ok'
} finally {
    Remove-Item -Recurse -Force $work
}
