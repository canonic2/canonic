# PowerShell 7.5+ preserves literal timestamps in SetValue requests.
# One private process per application. Never send global input.
#requires -Version 7.5
using namespace System.Windows.Automation
using namespace System.Diagnostics
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class WindowStatus {
    private delegate bool WindowProc(IntPtr hwnd, IntPtr param);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] static extern bool EnumWindows(WindowProc callback, IntPtr param);
    [DllImport("user32.dll")] static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
    public static void RequestClose(System.Diagnostics.Process process) {
        EnumWindows((hwnd, unused) => {
            if (process.HasExited) return false;
            if (GetWindowThreadProcessId(hwnd, out uint owner) != 0 && owner == process.Id)
                PostMessageW(hwnd, 0x0010, IntPtr.Zero, IntPtr.Zero); // WM_CLOSE
            return true;
        }, IntPtr.Zero);
    }
    static uint Owner(IntPtr window) {
        if (window == IntPtr.Zero || GetWindowThreadProcessId(window, out uint owner) == 0)
            throw new InvalidOperationException();
        return owner;
    }
    public static bool Active(uint pid) => Owner(GetForegroundWindow()) == pid;
    public static bool Visible(uint pid) {
        bool shown = false;
        bool complete = EnumWindows((hwnd, unused) => {
            if (IsWindowVisible(hwnd) && GetWindowThreadProcessId(hwnd, out uint owner) != 0 && owner == pid)
                shown = true;
            return true;
        }, IntPtr.Zero);
        if (!complete) throw new InvalidOperationException();
        return shown;
    }
}
'@
$target = $null
$lease = $null
$owned = $false
$breached = $false
$prior = $null

function Get-DesktopState {
    if (!$target -or $target.HasExited) { throw 'TARGET_EXITED' }
    if ($target.MainModule.FileName -ne $path) { throw 'STALE_TARGET' }
    try {
        $active = [WindowStatus]::Active($target.Id)
        $visible = [WindowStatus]::Visible($target.Id)
    } catch {
        $script:breached = $true
        throw 'PRESENTATION_VIOLATION'
    }
    if ($active -or ($hidden -and $visible)) { $script:breached = $true }
    if ($breached) { throw 'PRESENTATION_VIOLATION' }
    return @{ pid=$target.Id; active=$active; visible=$visible; dock=$null; breached=$false }
}

function Open-DesktopTarget($request) {
    $plan = $request.plan
    if ($lease -or $plan.assurance -ne 'monitored' -or $plan.mode -notin 'background','hidden') {
        throw 'CAPABILITY_UNAVAILABLE'
    }
    try {
        $script:lease = [IO.File]::Open($request.lease, 'OpenOrCreate', 'ReadWrite', 'None')
    } catch [IO.IOException] {
        if (($_.Exception.HResult -band 0xffff) -eq 32) { throw 'TARGET_BUSY' }
        throw 'LEASE_UNAVAILABLE'
    } catch { throw 'LEASE_UNAVAILABLE' }
    $script:path = (Get-Item -LiteralPath $plan.path).FullName
    $script:hidden = $plan.mode -eq 'hidden'
    if ($plan.strategy.kind -eq 'attach') {
        $script:target = [Process]::GetProcessById($plan.strategy.pid)
    } elseif ($plan.strategy.kind -eq 'launch_hidden') {
        $info = [ProcessStartInfo]::new($path)
        $info.UseShellExecute = $false
        $info.WindowStyle = [ProcessWindowStyle]::Hidden
        $info.RedirectStandardInput = $true
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        $script:target = [Process]::Start($info)
        $script:owned = $true
        $target.StandardInput.Close()
        $target.BeginOutputReadLine()
        $target.BeginErrorReadLine()
    } else { throw 'CAPABILITY_UNAVAILABLE' }
    return Get-DesktopState
}

function Add-DesktopControl($list, $node, $parent, $depth) {
    $state = $node.Current
    if ($depth -gt 48 -or $list.Count -ge 4096 -or $state.ProcessId -ne $target.Id) {
        throw 'INCONCLUSIVE'
    }
    $native = $state.ControlType.ProgrammaticName
    $role = $native.Split('.')[-1].ToLowerInvariant()
    if ($role -eq 'edit') { $role = 'textbox' }
    if ($role -eq 'radiobutton') { $role = 'radio' }
    if ($role -eq 'image') { $role = 'img' }
    $secure = $state.IsPassword
    $value = $null
    $label = ''
    if (!$secure) {
        $label = $state.Name
        $pattern = $null
        if ($node.TryGetCurrentPattern([ValuePattern]::Pattern, [ref]$pattern)) {
            $value = $pattern.Current.Value
        } elseif ($node.TryGetCurrentPattern([TogglePattern]::Pattern, [ref]$pattern)) {
            $value = $pattern.Current.ToggleState.ToString()
        }
    }
    $index = $list.Count
    $item = [ordered]@{parent=$parent; role=$role; native_role=$native; name=$label;
        identifier=$state.AutomationId; enabled=$state.IsEnabled; protected=$secure; value=$value}
    $list.Add(@{element=$node; data=$item; identity=($node.GetRuntimeId() -join '.')})
    if (!$secure) {
        $walker = [TreeWalker]::ControlViewWalker
        $child = $walker.GetFirstChild($node)
        while ($null -ne $child) {
            Add-DesktopControl $list $child $index ($depth+1)
            $child = $walker.GetNextSibling($child)
        }
    }
}

function Get-DesktopTree {
    $condition = [PropertyCondition]::new([AutomationElement]::ProcessIdProperty, [int]$target.Id)
    $windows = [AutomationElement]::RootElement.FindAll([TreeScope]::Children, $condition)
    $list = [Collections.Generic.List[object]]::new()
    foreach ($window in $windows) { Add-DesktopControl $list $window $null 0 }
    return ,$list
}

function Invoke-DesktopRequest($request) {
    if ($request.op -eq 'open') { return Open-DesktopTarget $request }
    $null = Get-DesktopState
    if ($request.op -eq 'capture') { throw 'CAPABILITY_UNAVAILABLE' }
    $tree = Get-DesktopTree
    if ($request.op -eq 'observe') {
        $script:prior = $tree
        return @{state=(Get-DesktopState); complete=$true; controls=@($tree | ForEach-Object { $_.data })}
    }
    if (!$prior -or $tree.Count -ne $prior.Count -or $request.index -lt 0 -or $request.index -ge $tree.Count) {
        throw 'STALE_ELEMENT'
    }
    for ($i=0; $i -lt $tree.Count; $i++) {
        if (!$tree[$i].identity -or $tree[$i].identity -ne $prior[$i].identity) {
            throw 'STALE_ELEMENT'
        }
        foreach ($field in $tree[$i].data.Keys) {
            if (![object]::Equals($tree[$i].data[$field], $prior[$i].data[$field])) {
                throw 'STALE_ELEMENT'
            }
        }
    }
    $script:prior = $null
    $entry = $tree[$request.index]
    if ($entry.data.protected -or !$entry.data.enabled) { throw 'PERMISSION_DENIED' }
    $patterns = @{press=[InvokePattern]::Pattern; select=[SelectionItemPattern]::Pattern;
        set_value=[ValuePattern]::Pattern}
    $kind = $request.action.kind
    $pattern = $null
    if (!$patterns.ContainsKey($kind) -or
        !$entry.element.TryGetCurrentPattern($patterns[$kind], [ref]$pattern)) {
        if ($kind -ne 'press' -or
            !$entry.element.TryGetCurrentPattern([TogglePattern]::Pattern, [ref]$pattern)) {
            throw 'CAPABILITY_UNAVAILABLE'
        }
        $kind = 'toggle'
    }
    $null = Get-DesktopState
    try {
        switch ($kind) {
            'press' { $pattern.Invoke() }
            'toggle' { $pattern.Toggle() }
            'select' { $pattern.Select() }
            'set_value' { $pattern.SetValue($request.action.value) }
        }
        return Get-DesktopState
    } catch { throw 'INPUT_UNCERTAIN' }
}

function Close-DesktopTarget {
    if ($owned -and $target -and !$target.HasExited) {
        [WindowStatus]::RequestClose($target)
        if (!$target.WaitForExit(4000)) {
            $target.Kill()
            if (!$target.WaitForExit(2000)) { throw 'CLEANUP_FAILED' }
        }
    }
}

try {
    $reader = [IO.StreamReader]::new([Console]::OpenStandardInput())
    while ($true) {
        $line = $reader.ReadLineAsync()
        while (!$breached -and !$line.Wait(150)) {
            if ($target) { try { $null = Get-DesktopState } catch { $breached = $true } }
        }
        if ($null -eq $line.Result) { break }
        $message = ConvertFrom-Json -InputObject $line.Result -DateKind String
        try {
            if ($message.op -eq 'close') {
                Close-DesktopTarget
                $answer = @{ok=$true}
            } else { $answer = @{ok=(Invoke-DesktopRequest $message)} }
        } catch {
            $code = $_.Exception.Message
            if ($code -notin 'STALE_TARGET','STALE_ELEMENT','TARGET_EXITED','PRESENTATION_VIOLATION','TARGET_BUSY','LEASE_UNAVAILABLE',
                'PERMISSION_DENIED','CAPABILITY_UNAVAILABLE','INCONCLUSIVE','INPUT_UNCERTAIN','CLEANUP_FAILED') {
                $code = if ($message.op -eq 'act') { 'INPUT_UNCERTAIN' } else { 'INCONCLUSIVE' }
            }
            $answer = @{error=$code}
        }
        [Console]::WriteLine((ConvertTo-Json -InputObject $answer -Depth 6 -Compress))
        if ($message.op -eq 'close') { break }
    }
} finally { Close-DesktopTarget }
