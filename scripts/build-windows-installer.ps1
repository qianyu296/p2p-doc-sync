# Trusted CI runner only. Production key is scoped to a protected GitHub environment.
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$mode = $env:P2P_SIGNING_MODE
if ($mode -notin @('test','release')) { throw 'Unknown signing mode' }
$cli = '@tauri-apps/cli@2.13.1'
$signDir = Join-Path $env:RUNNER_TEMP ('p2p-updater-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $signDir | Out-Null
Push-Location "$root/pc-client"
try {
    if ($mode -eq 'release') {
        if ($env:GITHUB_REF -ne 'refs/heads/main' -or $env:GITHUB_EVENT_NAME -ne 'workflow_dispatch') { throw 'Release signing requires explicit main dispatch' }
        if (-not $env:TAURI_SIGNING_PRIVATE_KEY -or -not $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -or -not $env:DOC_SYNC_UPDATER_PUBKEY) { throw 'Protected Tauri signing credentials are missing' }
    } else {
        # Ephemeral CI-only updater key. No release workflow may publish it.
        $key = Join-Path $signDir 'test.key'
        $password = [Guid]::NewGuid().ToString('N')
        Write-Host "::add-mask::$password"
        $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = $password
        & npm exec --yes --package=$cli -- tauri signer generate -w $key -p $password | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'CI key generation failed' }
        $env:TAURI_SIGNING_PRIVATE_KEY = $key
        $env:DOC_SYNC_UPDATER_PUBKEY = (Get-Content -Raw "$key.pub").Trim()
    }
    $config = Join-Path $signDir 'updater-config.json'
    @{bundle=@{createUpdaterArtifacts=$true};plugins=@{updater=@{pubkey=$env:DOC_SYNC_UPDATER_PUBKEY}}} | ConvertTo-Json -Depth 5 -Compress | Set-Content -Encoding utf8 $config
    & npm exec --yes --package=$cli -- tauri build --bundles nsis --ci --config $config -- --locked
    if ($LASTEXITCODE -ne 0) { throw 'Tauri NSIS installer build failed' }
    $setups = @(Get-ChildItem "$root/target/release/bundle/nsis/*-setup.exe")
    if ($setups.Count -ne 1 -or -not (Test-Path ($setups[0].FullName+'.sig'))) { throw 'Expected one signed NSIS setup.exe' }
    $dist = Join-Path $root 'dist/windows-installer'
    New-Item -ItemType Directory -Path $dist | Out-Null
    $name = 'p2p-doc-sync-windows-x64-setup.exe'
    Copy-Item $setups[0].FullName "$dist/$name"
    Copy-Item ($setups[0].FullName + '.sig') "$dist/$name.sig"
    Set-Location $root
    python product_release.py receipt-windows --directory $dist --client target/release/pc-client.exe --mode $mode
    if ($LASTEXITCODE -ne 0) { throw 'Installer receipt failed' }
} finally {
    Pop-Location
    Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY -ErrorAction SilentlyContinue
    Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
    Remove-Item Env:DOC_SYNC_UPDATER_PUBKEY -ErrorAction SilentlyContinue
    Remove-Item -Recurse -Force $signDir
}
