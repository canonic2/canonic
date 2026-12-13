# Prints `ready`, reads a process ID from standard input, then sends Ctrl-Break
# to that process group. Preparing first keeps PowerShell's startup out of the
# target's time limit. The imports are emitted directly because Add-Type would
# start a C# compiler.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$name = 'ShieldConsoleFixture'
$assembly = [AppDomain]::CurrentDomain.DefineDynamicAssembly([Reflection.AssemblyName]::new($name), [Reflection.Emit.AssemblyBuilderAccess]::Run)
$type = $assembly.DefineDynamicModule($name).DefineType($name, [Reflection.TypeAttributes]'Public, Class')
$import = [Runtime.InteropServices.DllImportAttribute]
$fields = [Reflection.FieldInfo[]]@($import.GetField('SetLastError'), $import.GetField('PreserveSig'))
$attribute = [Reflection.Emit.CustomAttributeBuilder]::new($import.GetConstructor([Type[]]@([string])), [object[]]@('kernel32.dll'), $fields, [object[]]@($true, $true))
$functions = @{
    AttachConsole = [Type[]]@([uint32])
    GenerateConsoleCtrlEvent = [Type[]]@([uint32], [uint32])
    FreeConsole = [Type[]]@()
}
foreach ($function in $functions.GetEnumerator()) {
    $method = $type.DefineMethod($function.Key, [Reflection.MethodAttributes]'Public, Static', [bool], $function.Value)
    $method.SetCustomAttribute($attribute)
}
$console = $type.CreateType()

function Assert-Call([bool]$succeeded, [string]$call) {
    $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
    if (!$succeeded) {
        throw "$call failed ($code): $([ComponentModel.Win32Exception]::new($code).Message)"
    }
}

[Console]::Out.WriteLine('ready')
[Console]::Out.Flush()
$target = [uint32][Console]::In.ReadLine()
Assert-Call ($console::FreeConsole()) 'FreeConsole'
Assert-Call ($console::AttachConsole($target)) 'AttachConsole'
try {
    Assert-Call ($console::GenerateConsoleCtrlEvent(1, $target)) 'GenerateConsoleCtrlEvent'
} finally {
    $null = $console::FreeConsole()
}
