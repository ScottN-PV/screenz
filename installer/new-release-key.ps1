#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$KeyPath
)
$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName System.Security.Cryptography.ProtectedData -ErrorAction SilentlyContinue

if ([string]::IsNullOrWhiteSpace($KeyPath)) {
    throw 'Invalid key path.'
}
$KeyPath = [IO.Path]::GetFullPath($KeyPath, (Get-Location).ProviderPath)

if (Test-Path -LiteralPath $KeyPath) {
    throw 'Release key already exists. Refusing to overwrite.'
}

$dir = Split-Path -Parent $KeyPath
if (!$dir) { throw 'Invalid key path.' }
$dirFull = [IO.Path]::GetFullPath($dir).TrimEnd('\', '/')
$profileFull = if ($env:USERPROFILE) { [IO.Path]::GetFullPath($env:USERPROFILE).TrimEnd('\', '/') } else { '' }
$rootFull = [IO.Path]::GetPathRoot($dirFull).TrimEnd('\', '/')
if (($profileFull -and $dirFull.Equals($profileFull, [StringComparison]::OrdinalIgnoreCase)) -or
    $dirFull.Equals($rootFull, [StringComparison]::OrdinalIgnoreCase)) {
    throw "Refusing to tighten ACLs on unsafe folder: $dirFull. Use a dedicated empty subfolder."
}
if (Test-Path -LiteralPath $dirFull) {
    if (!(Test-Path -LiteralPath $dirFull -PathType Container)) {
        throw "Key parent path is not a folder: $dirFull"
    }
    $existing = @(Get-ChildItem -LiteralPath $dirFull -Force -ErrorAction Stop)
    if ($existing.Count -gt 0) {
        throw "Refusing to use non-empty folder ($($existing.Count) existing item(s)): $dirFull. Use a dedicated empty subfolder."
    }
}
$null = New-Item -ItemType Directory -Force -Path $dirFull

# Restrict folder DACL strictly to the current user and SYSTEM (without touching SACL).
$dirInfo = [IO.DirectoryInfo]::new($dir)
$acl = [IO.FileSystemAclExtensions]::GetAccessControl($dirInfo, [Security.AccessControl.AccessControlSections]::Access)
$acl.SetAccessRuleProtection($true, $false)
foreach ($rule in @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]))) {
    [void]$acl.RemoveAccessRuleSpecific($rule)
}
$userSid = [Security.Principal.WindowsIdentity]::GetCurrent().User
$sysSid = [Security.Principal.SecurityIdentifier]::new([Security.Principal.WellKnownSidType]::LocalSystemSid, $null)
$inherit = [Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [Security.AccessControl.InheritanceFlags]::ObjectInherit
$prop = [Security.AccessControl.PropagationFlags]::None
$allow = [Security.AccessControl.AccessControlType]::Allow
$full = [Security.AccessControl.FileSystemRights]::FullControl
$acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($userSid, $full, $inherit, $prop, $allow))
$acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sysSid, $full, $inherit, $prop, $allow))
[IO.FileSystemAclExtensions]::SetAccessControl($dirInfo, $acl)

$key = [Security.Cryptography.ECDsa]::Create([Security.Cryptography.ECCurve+NamedCurves]::nistP256)
$pkcs8 = $null
try {
    $pkcs8 = $key.ExportPkcs8PrivateKey()
    $protected = [Security.Cryptography.ProtectedData]::Protect(
        $pkcs8,
        $null,
        [Security.Cryptography.DataProtectionScope]::CurrentUser
    )

    $createdLocal = $false
    try {
        $stream = [IO.File]::Open($KeyPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        $createdLocal = $true
        try {
            $stream.Write($protected, 0, $protected.Length)
            $stream.Flush($true)
        } finally {
            $stream.Dispose()
        }
    } catch {
        if ($createdLocal -and (Test-Path -LiteralPath $KeyPath)) {
            try { Remove-Item -LiteralPath $KeyPath -Force -ErrorAction Stop } catch {}
        }
        throw
    }

    $q = $key.ExportParameters($false).Q
    if ($key.KeySize -ne 256 -or $q.X.Length -ne 32 -or $q.Y.Length -ne 32) {
        throw 'Unexpected P-256 public key size.'
    }
    [Convert]::ToHexString([byte[]]($q.X + $q.Y))
} finally {
    if ($null -ne $pkcs8) { [Array]::Clear($pkcs8, 0, $pkcs8.Length) }
    $key.Dispose()
}
