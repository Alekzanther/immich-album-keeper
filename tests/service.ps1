# Tests the real Windows service. Needs administrator rights; made for a throwaway CI machine.
$ErrorActionPreference = 'Stop'
$exe = "$PWD/target/release/immich-album-keeper.exe"
$work = Join-Path $env:RUNNER_TEMP 'Family pictures & sånt'
$pics = Join-Path $work 'Skannade foton åäö'
$url = 'http://127.0.0.1:22831/api'
New-Item -ItemType Directory -Force "$pics/1975/Jul", "$pics/1976" | Out-Null
$mock = Start-Process "$PWD/target/debug/examples/mock_immich.exe" 22831 -PassThru -WindowStyle Hidden
$config = Join-Path $work 'config.yaml'
@"
immich:
  serverApiUrl: $url
  apiKey: k
watch:
  sources:
  - path: '$pics'
    albumName: ''
    extensions:
    - .jpg
    syncMode: uploadAll
"@ | Set-Content -Encoding utf8 $config

function Photo($path, $text) {
    [IO.File]::WriteAllText("$pics/$path", $text)
    $sum = (Get-FileHash "$pics/$path" -Algorithm SHA1).Hash.ToLower()
    Invoke-RestMethod "$url/upload" -Method Post -Body (@{ checksum = $sum } | ConvertTo-Json) -ContentType application/json | Out-Null
}
function Expect($what, $want) {
    for ($i = 0; $i -lt 30; $i++) {
        $got = (Invoke-RestMethod "$url/dump" | ConvertTo-Json -Compress)
        if ($got -eq $want) { Write-Host "ok: $what  $got"; return }
        Start-Sleep 1
    }
    throw "$what`: wanted $want, got $got"
}
function Run { & $exe @args; if ($LASTEXITCODE) { throw "exit code $LASTEXITCODE from $args" } }

try {
    Photo '1975/Jul/a.jpg' '1'; Photo '1975/Jul/b.jpg' '2'; Photo '1976/c.jpg' '3'
    Run preview --config $config
    Run install --yes --interval-secs 2 --config $config
    Expect 'albums made by the service' '{"1975 / Jul":2,"1976":1}'
    $s = Get-CimInstance Win32_Service -Filter "Name='ImmichAlbumKeeper'"
    Write-Host "$($s.State) $($s.StartMode) $($s.StartName) $($s.PathName)"
    if ($s.StartMode -ne 'Auto' -or $s.State -ne 'Running') { throw 'service is not automatic and running' }

    Move-Item "$pics/1975/Jul/a.jpg" "$pics/1976/a.jpg"
    Expect 'moved photo' '{"1975 / Jul":1,"1976":2}'
    Rename-Item "$pics/1976" 'Örebro 1976'
    Expect 'renamed folder' '{"1975 / Jul":1,"Örebro 1976":2}'

    $t = Measure-Command { Stop-Service ImmichAlbumKeeper }
    Write-Host "stopped in $($t.TotalSeconds) s"
    Photo '1975/Jul/ny.jpg' '4'
    Start-Service ImmichAlbumKeeper
    Expect 'catches up after a restart' '{"1975 / Jul":2,"Örebro 1976":2}'

    Run install --yes --interval-secs 2 --config $config
    Photo '1975/Jul/ny2.jpg' '5'
    Expect 'installing again upgrades' '{"1975 / Jul":3,"Örebro 1976":2}'

    # A crash must not leave it dead: Windows restarts it after a minute.
    if (-not ((sc.exe qfailure ImmichAlbumKeeper) -match 'RESTART')) { throw 'no restart after failure' }
    Run status
    Run uninstall
    if (Get-Service ImmichAlbumKeeper -ErrorAction SilentlyContinue) { throw 'service still there' }
    Expect 'albums stay after uninstall' '{"1975 / Jul":3,"Örebro 1976":2}'
}
finally {
    Get-Content "$env:ProgramFiles/Immich Album Keeper/data/keeper.log" -ErrorAction SilentlyContinue
    Stop-Process $mock -ErrorAction SilentlyContinue
}
