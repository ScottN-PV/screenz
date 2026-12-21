#Requires -Version 7.0
param([Parameter(Mandatory)][string]$Binary)
$ErrorActionPreference='Stop'
$allowed=@(
    'advapi32.dll','bcrypt.dll','bcryptprimitives.dll','combase.dll','comdlg32.dll','crypt32.dll',
    'd3d11.dll','d3dcompiler_47.dll','dcomp.dll','dwmapi.dll','dxgi.dll',
    'gdi32.dll','kernel32.dll','msimg32.dll','ntdll.dll','ole32.dll',
    'oleaut32.dll','propsys.dll','shell32.dll','user32.dll','windowscodecs.dll',
    'winhttp.dll','winmm.dll','wtsapi32.dll','api-ms-win-core-synch-l1-2-0.dll',
    'api-ms-win-core-winrt-l1-1-0.dll','api-ms-win-shcore-scaling-l1-1-1.dll'
)
$file=[IO.File]::OpenRead((Resolve-Path -LiteralPath $Binary).Path)
try {
    $reader=[Reflection.PortableExecutable.PEReader]::new($file)
    $pe=$reader.PEHeaders.PEHeader
    if($pe.Magic -ne 'PE32Plus' -or $pe.DelayImportTableDirectory.Size -ne 0){
        throw 'Expected a 64-bit image without delay imports.'
    }
    $dir=$pe.ImportTableDirectory
    $names=for($i=0;$i+20 -le $dir.Size;$i+=20){
        $ptr=$reader.GetSectionData($dir.RelativeVirtualAddress+$i+12).GetContent(0,4)
        $rva=[BitConverter]::ToUInt32([byte[]]$ptr,0)
        if(!$rva){break}
        $name=$reader.GetSectionData([int]$rva)
        $bytes=[byte[]]$name.GetContent(0,[Math]::Min(256,$name.Length))
        $dll=[Text.Encoding]::ASCII.GetString($bytes,0,[Array]::IndexOf($bytes,[byte]0)).ToLowerInvariant()
        if($dll -notin $allowed){throw "Unexpected dependency: $dll"}
        $dll
    }
    if(!$names -or $i+20 -gt $dir.Size){throw 'Invalid import directory.'}
    $cfg=$pe.LoadConfigTableDirectory
    if($cfg.Size -lt 80){throw 'Missing load configuration.'}
    $flags=$reader.GetSectionData($cfg.RelativeVirtualAddress).GetContent(78,2)
    if([BitConverter]::ToUInt16([byte[]]$flags,0) -ne 0x800){throw 'Missing System32 import restriction.'}
    'System32 imports: '+(($names|Sort-Object -Unique) -join ', ')
} finally {
    if($reader){$reader.Dispose()}
    $file.Dispose()
}
