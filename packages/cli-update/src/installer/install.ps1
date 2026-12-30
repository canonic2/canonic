    $ErrorActionPreference = 'Stop'
    $productName = switch ($product) {
        'hub' { 'Hub' }
        'shield' { 'Shield' }
        'testrun' { 'Testrun' }
        'workbench' { 'Workbench' }
        default { throw 'Unsupported Canonic installer.' }
    }
    # A bundled product keeps its release folder, with bin\ and share\, on PATH;
    # the others copy one executable to a stable folder.
    $bundled = $product -in 'testrun', 'workbench'
    $arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    $target = switch ($arch) {
        'Arm64' { 'aarch64-pc-windows-msvc' }
        'X64' { 'x86_64-pc-windows-msvc' }
        default { throw 'This installer supports Windows ARM64 and x64.' }
    }

    $site = "https://canonic.sh/$product"
    $manifest = (Invoke-WebRequest -UseBasicParsing -Uri "$site/install-manifest.txt").Content
    $entries = @($manifest -split '\r?\n' | Where-Object { $_ -clike "$target *" })
    if ($entries.Count -ne 1 -or $entries[0] -cnotmatch '^\S+ ([0-9a-f]{64}) (https://\S+)$') {
        $installPage = if ($product -eq 'hub') { "$site/install/" } else { "$site/#install" }
        throw "No verified archive is listed for this host. See $installPage."
    }
    $digest = $Matches[1]
    $url = $Matches[2]
    $name = ($url -split '/')[-1]
    if ($name -cnotmatch "^$product-([0-9]+\.[0-9]+\.[0-9]+)-$target\.zip$") { throw 'Invalid release archive name.' }
    $version = $Matches[1]
    if ($url -cne "https://github.com/canonic2/canonic/releases/download/$product/v$version/$name") {
        throw 'Unexpected archive location.'
    }

    $prefix = Join-Path $env:LOCALAPPDATA "Canonic\$productName"
    $releases = Join-Path $prefix 'releases'
    $packageName = [IO.Path]::GetFileNameWithoutExtension($name)
    $destination = Join-Path $releases $packageName
    $relative = if ($bundled) { "bin\$product.exe" } else { "$product.exe" }
    $updating = @UPDATE_MODE@
    if ($updating) {
        [Console]::WriteLine("release $version")
        $decision = [Console]::ReadLine()
        if ($decision -ceq 'stop') { exit 0 }
        if ($decision -cne 'install') { throw 'Update interrupted.' }
    }
    function Test-Package($root) {
        $binary = Join-Path $root $relative
        if (!(Test-Path -LiteralPath $binary -PathType Leaf)) { throw "Missing executable in $root." }
        if ($bundled -and !(Test-Path -LiteralPath (Join-Path $root "share\$product") -PathType Container)) {
            throw "Missing $productName resources in $root."
        }
    }
    function Update-CanonicUserPath($key, $bin, $releases) {
        $oldPath = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        $kind = if ($null -eq $oldPath) { [Microsoft.Win32.RegistryValueKind]::String } else { $key.GetValueKind('Path') }
        if ($kind -notin @([Microsoft.Win32.RegistryValueKind]::String, [Microsoft.Win32.RegistryValueKind]::ExpandString)) {
            throw 'The user PATH registry value is not a string.'
        }
        $entry = $bin
        $found = $false
        $remaining = @(
            if ($oldPath) {
                foreach ($part in ($oldPath -split ';')) {
                    $resolved = if ($kind -eq [Microsoft.Win32.RegistryValueKind]::ExpandString) {
                        [Environment]::ExpandEnvironmentVariables($part)
                    } else { $part }
                    if ($resolved -ieq $bin) {
                        if (!$found) { $entry = $part; $found = $true }
                    } elseif ($resolved.Contains(';') -or !$resolved.StartsWith("$releases\", [StringComparison]::OrdinalIgnoreCase)) {
                        $part
                    }
                }
            }
        )
        $newPath = (@($entry) + $remaining) -join ';'
        if ($newPath -ceq $oldPath) { return $false }
        $key.SetValue('Path', $newPath, $kind)
        return $true
    }

    $receipt = '{"format":1,"product":"' + $product + '","version":"' + $version + '","target":"' + $target + '","archiveSha256":"' + $digest + '"}'
    $work = $null
    $lock = $null
    try {
        [IO.Directory]::CreateDirectory($releases) | Out-Null
        $lock = [IO.File]::Open((Join-Path $releases '.install-lock'), 'OpenOrCreate', 'ReadWrite', 'None')
        if ($updating) {
            $running = [IO.Path]::GetFullPath($env:CANONIC_UPDATE_EXE)
            $expected = if ($bundled) {
                Join-Path $releases "$product-$env:CANONIC_UPDATE_VERSION-$target\$relative"
            } else {
                Join-Path $prefix "bin\$relative"
            }
            if ($running -ine $expected) {
                throw 'Run the command installed by the Canonic installer. Update a manual installation from its archive.'
            }
        }
        $work = Join-Path $releases ('.install-' + [Guid]::NewGuid())
        New-Item -ItemType Directory -Path $work -Force | Out-Null
        $archive = Join-Path $work $name
        Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $archive
        if ($updating) { [Console]::WriteLine('verifying') }
        if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ine $digest) {
            throw 'Archive SHA-256 does not match the release manifest.'
        }
        @VERIFY_RELEASE@
        if ($updating) { [Console]::WriteLine('installing') }
        $extracted = Join-Path $work 'extracted'
        Expand-Archive -LiteralPath $archive -DestinationPath $extracted
        $package = if ($product -eq 'shield') { $extracted } else { Join-Path $extracted $packageName }
        Test-Package $package
        if ($bundled) {
            [IO.File]::WriteAllText((Join-Path $package '.canonic-installation.json'), $receipt)
            # Restore the previous release if replacement fails.
            if (Test-Path -LiteralPath $destination -PathType Container) {
                try {
                    [IO.Directory]::Move($destination, (Join-Path $work 'previous'))
                } catch {
                    throw "Cannot replace $destination. Close $productName and retry."
                }
            }
            [IO.Directory]::Move($package, $destination)
            $package = $destination
        }

        $executable = Join-Path $package $relative
        $bin = Split-Path -Parent $executable
        if (!$bundled) {
            try {
                $ErrorActionPreference = 'Continue'
                $reportedVersion = & $executable --version
                $started = $? -and $LASTEXITCODE -eq 0
            } finally {
                $ErrorActionPreference = 'Stop'
            }
            if (!$started) { throw "The verified $productName executable could not run on this host. See the installation guide for supported platforms." }
            if ($reportedVersion -isnot [string] -or $reportedVersion -cne "$product $version") {
                throw "The verified $productName executable reported an unexpected version."
            }
            $bin = Join-Path $prefix 'bin'
            [IO.Directory]::CreateDirectory($bin) | Out-Null
            $stable = Join-Path $bin "$product.exe"
            $temporary = Join-Path $bin (".$product-" + [Guid]::NewGuid())
            try {
                [IO.File]::Copy($executable, $temporary)
                if (!(Test-Path -LiteralPath $destination)) {
                    [IO.Directory]::Move($package, $destination)
                }
                if ([IO.File]::Exists($stable) -and $updating) {
                    # A running image can be renamed but cannot be overwritten.
                    foreach ($image in [IO.Directory]::EnumerateFiles($releases, ".$product-previous-*.exe")) {
                        if ([IO.Path]::GetFileName($image) -match "^\.$product-previous-[0-9a-f]{32}\.exe$") {
                            try { [IO.File]::Delete($image) } catch [IO.IOException] {} catch [UnauthorizedAccessException] {}
                        }
                    }
                    $old = Join-Path $releases (".$product-previous-" + [Guid]::NewGuid().ToString('N') + '.exe')
                    [IO.File]::Move($stable, $old)
                    try {
                        [IO.File]::Move($temporary, $stable)
                    } catch {
                        [IO.File]::Move($old, $stable)
                        throw
                    }
                } elseif ([IO.File]::Exists($stable)) {
                    [IO.File]::Replace($temporary, $stable, [NullString]::Value)
                } else {
                    [IO.File]::Move($temporary, $stable)
                }
            } finally {
                [IO.File]::Delete($temporary)
            }
            $executable = $stable
            if ($product -eq 'hub') {
                & $executable __mcp-installation $executable
                if ($LASTEXITCODE -ne 0) {
                    throw 'Hub was installed, but could not publish its update receipt. Rerun the installer from https://canonic.sh/hub/install/.'
                }
            }
            if ($product -eq 'shield') {
                try {
                    $ErrorActionPreference = 'Continue'
                    $publication = & $executable mcp serve --publish-installation $executable 2>&1
                    $publicationStatus = $LASTEXITCODE
                } finally {
                    $ErrorActionPreference = 'Stop'
                }
                # Older releases report an unknown flag with exit code 2.
                if ($publicationStatus -notin 0, 2) {
                    throw "Shield was installed, but could not publish its MCP update. Rerun the installer from https://canonic.sh/shield/install/. $publication"
                }
            }
        }
    } finally {
        try {
          if ($work -and [IO.Directory]::Exists($work)) {
            $previous = Join-Path $work 'previous'
            if ([IO.Directory]::Exists($previous) -and ![IO.Directory]::Exists($destination)) {
                [IO.Directory]::Move($previous, $destination)
            }
            try {
                Remove-Item -LiteralPath $work -Recurse -Force
            } catch {
                Write-Warning "Close $productName and remove the leftover staging directory at $work."
            }
          }
        } finally {
            if ($lock) { $lock.Dispose() }
        }
    }

    # The Workbench extension keeps a marked wrapper here, which would outlive
    # an uninstalled extension and could shadow the installed command.
    $wrapper = Join-Path $HOME '.local\bin\workbench.cmd'
    if ($product -eq 'workbench' -and (Test-Path -LiteralPath $wrapper -PathType Leaf) -and
        ([IO.File]::ReadAllText($wrapper)).StartsWith("@rem Canonic Workbench`r`n", [StringComparison]::Ordinal)) {
        Remove-Item -LiteralPath $wrapper
    }

    $environment = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    try {
        $changed = Update-CanonicUserPath $environment $bin $releases
    } finally {
        $environment.Dispose()
    }
    if ($changed) {
        try {
            if (!('Canonic.CanonicInstallerEnvironment' -as [type])) {
                Add-Type -Name CanonicInstallerEnvironment -Namespace Canonic -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern IntPtr SendMessageTimeout(IntPtr window, uint message, UIntPtr wParam,
    string lParam, uint flags, uint timeout, out UIntPtr result);
'@
            }
            $result = [UIntPtr]::Zero
            [void][Canonic.CanonicInstallerEnvironment]::SendMessageTimeout(
                [IntPtr]0xffff, 0x001a, [UIntPtr]::Zero, 'Environment', 0x0002, 1000, [ref]$result)
        } catch {
            Write-Warning 'User PATH was saved. Sign out and back in if new terminals still use the old PATH.'
        }
    }
    if ($updating) { [Console]::WriteLine('installed'); exit 0 }
    Write-Output "Installed $productName $version at $executable"
    Write-Output "Open a new PowerShell window and run $product --version."
