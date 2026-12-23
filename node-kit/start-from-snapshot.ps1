# Starts this node from the latest state snapshot: seconds instead of replaying the whole chain.
# Checks: sha256 of the download and of the unpacked file, the block hash agreed by the snapshot server
# and the public RPC; the node then checks the state root, the genesis and the >2/3 validator signatures.
# Run in PowerShell from this folder:   powershell -ExecutionPolicy Bypass -File .\start-from-snapshot.ps1
param([string]$Config = "config.toml")
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"   # the progress bar makes downloads very slow in Windows PowerShell 5.1
Set-Location $PSScriptRoot
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
if (-not (Test-Path $Config)) { Copy-Item config.example.toml $Config }
$base = "https://unicrium.network/snapshots/"
$info = Invoke-RestMethod ($base + "latest.json")
if ($info.download -notmatch '^[A-Za-z0-9._-]+$') { throw "bad snapshot name" }
Write-Host "snapshot of block $($info.height)"
Invoke-WebRequest ($base + $info.download) -OutFile snap.gz -UseBasicParsing
if ((Get-FileHash snap.gz -Algorithm SHA256).Hash.ToLower() -ne $info.download_sha256.ToLower()) { throw "the downloaded snapshot is damaged" }
$in = [IO.File]::OpenRead("$PSScriptRoot\snap.gz"); $out = [IO.File]::Create("$PSScriptRoot\snap")
$gz = New-Object IO.Compression.GZipStream($in, [IO.Compression.CompressionMode]::Decompress)
$gz.CopyTo($out); $gz.Close(); $out.Close(); $in.Close(); Remove-Item snap.gz
if ((Get-FileHash snap -Algorithm SHA256).Hash.ToLower() -ne $info.snap_sha256.ToLower()) { throw "the unpacked snapshot is damaged" }
$body = @{ jsonrpc = "2.0"; id = 1; method = "eth_getBlockByNumber"; params = @(("0x{0:x}" -f [int64]$info.height), $false) } | ConvertTo-Json
$rpc = Invoke-RestMethod "https://rpc.unicrium.network" -Method Post -ContentType "application/json" -Body $body
if ($rpc.result.hash.ToLower() -ne $info.block_hash.ToLower()) { throw "the snapshot server and the RPC disagree about block $($info.height)" }
& .\unicrium.exe state-sync --config $Config --file snap --trusted-hash $info.block_hash
if ($LASTEXITCODE -ne 0) { throw "state sync failed" }
Remove-Item snap
Write-Host "Done. Start the node with:  .\unicrium.exe run --config $Config"
