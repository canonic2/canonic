# Dot-source from the SSH acceptance controller while the test runs interactively.
# Only a marked temporary home and one of the supplied fixture images may run.
function Invoke-HubAuthNetworkStore {
    param([string]$Exchange,[string]$Images,[string]$Fixtures,[string]$Tests)
    $ErrorActionPreference='Stop'
    function Get-FixturePath([string]$value) {
        $slash=[char]92
        $namespace=([string]$slash)+$slash+'?'+$slash
        if($value.StartsWith($namespace,[StringComparison]::Ordinal)){$value=$value.Substring(4)}
        return [IO.Path]::GetFullPath($value)
    }
    $requestPath=Join-Path $Exchange 'request.json'
    $resultPath=Join-Path $Exchange 'result.json'
    if(!(Test-Path (Join-Path $Exchange '.hub-auth-store-exchange'))){throw 'Unmarked exchange'}
    $request=Get-Content -Raw -LiteralPath $requestPath | ConvertFrom-Json
    if($request.phase -ne 'start' -or $request.nonce -notmatch '^[a-zA-Z0-9_-]{1,128}$'){throw 'Invalid network-store request'}
    $actor=Get-FixturePath $request.executable
    $allowed=@('source.exe','successor-0.exe','successor-1.exe') | ForEach-Object {[IO.Path]::GetFullPath((Join-Path $Images $_))}
    if($actor -notin $allowed -or ((Get-Item -LiteralPath $actor).Attributes -band [IO.FileAttributes]::ReparsePoint)){throw 'Foreign fixture image'}
    $test=Get-CimInstance Win32_Process -Filter "ProcessId=$([uint32]$request.pid)"
    $testPrefix=(Get-FixturePath $Tests).TrimEnd([char]92)+[char]92
    if(!$test -or !$test.ExecutablePath -or !(Get-FixturePath $test.ExecutablePath).StartsWith($testPrefix,[StringComparison]::OrdinalIgnoreCase) -or !$test.CommandLine.Contains('auth_handover_native_store_windows_network_session_recovers_without_reauthorizing')){throw 'Foreign or absent fixture test process'}
    $fixtureHome=Get-FixturePath $request.home
    $fixture=Split-Path -Parent $fixtureHome
    $prefix=[IO.Path]::GetFullPath($Fixtures).TrimEnd('\')+'\'
    if(!$fixtureHome.StartsWith($prefix,[StringComparison]::OrdinalIgnoreCase) -or (Split-Path -Leaf $fixtureHome) -ne '.hub'){throw 'Foreign fixture home'}
    if(((Get-Item -LiteralPath $fixture).Attributes -band [IO.FileAttributes]::ReparsePoint) -or (Get-Content -Raw -LiteralPath (Join-Path $fixture '.hub-auth-network-fixture')) -ne $request.nonce){throw 'Unmarked or redirected fixture'}
    $nonce=$request.nonce
    $priorUser=$env:HUB_TEST_USER_DIR
    $priorAgent=$env:HUB_TEST_AGENT_HOME
    $priorStore=$env:HUB_TEST_CREDENTIAL_STORE
    function Write-Phase([string]$phase) {
        $json=@{nonce=$nonce;phase=$phase} | ConvertTo-Json -Compress
        [IO.File]::WriteAllText($resultPath,$json,[Text.UTF8Encoding]::new($false))
    }
    try {
        $env:HUB_TEST_USER_DIR=$fixtureHome
        $env:HUB_TEST_AGENT_HOME=Join-Path $fixture 'home'
        Remove-Item Env:HUB_TEST_CREDENTIAL_STORE -ErrorAction SilentlyContinue
        $headers=& $actor mcp auth headers 2>$null
        if($LASTEXITCODE -ne 0 -or $headers -ne '{}'){throw 'Network-logon manager did not become ready'}
        $list=& $actor mcp auth list --json 2>$null
        if($LASTEXITCODE -ne 0){throw 'Network-logon inspection failed'}
        $state=($list | ConvertFrom-Json).data.items[0].state
        if($state -ne 'waiting_for_store'){throw 'Network-logon store was not reported unavailable'}
        Write-Phase 'ready'
        $until=[DateTime]::UtcNow.AddSeconds(60)
        do {
            Start-Sleep -Milliseconds 20
            $observed=$null
            try {$observed=Get-Content -Raw -LiteralPath $requestPath | ConvertFrom-Json} catch {continue}
        } while((!$observed -or $observed.nonce -ne $nonce -or $observed.phase -ne 'observed') -and [DateTime]::UtcNow -lt $until)
        if(!$observed -or $observed.nonce -ne $nonce -or $observed.phase -ne 'observed'){throw 'Interactive unavailable-store observation expired'}
        $null=& $actor mcp auth manager drain --json 2>$null
        if($LASTEXITCODE -ne 0){throw 'Network-logon manager did not stop'}
        Write-Phase 'stopped'
    } catch {
        $null=& $actor mcp auth manager drain --json 2>$null
        Write-Phase 'failed'
        throw
    } finally {
        if($null -eq $priorUser){Remove-Item Env:HUB_TEST_USER_DIR -ErrorAction SilentlyContinue}else{$env:HUB_TEST_USER_DIR=$priorUser}
        if($null -eq $priorAgent){Remove-Item Env:HUB_TEST_AGENT_HOME -ErrorAction SilentlyContinue}else{$env:HUB_TEST_AGENT_HOME=$priorAgent}
        if($null -eq $priorStore){Remove-Item Env:HUB_TEST_CREDENTIAL_STORE -ErrorAction SilentlyContinue}else{$env:HUB_TEST_CREDENTIAL_STORE=$priorStore}
    }
}
