#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$KeyFile,
    [Parameter(Mandatory)][string]$Notes,
    [switch]$TestIdentity,
    [string]$AzureSigningMetadata,
    [string]$SignToolPath,
    [string]$AzureSigningDlib
)
$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName System.Security.Cryptography.ProtectedData -ErrorAction SilentlyContinue

if ($Notes.Contains([char]0)) { throw 'Notes cannot contain NUL.' }
if ([Text.Encoding]::UTF8.GetByteCount($Notes) -gt 1024) { throw 'Notes exceed 1024 bytes.' }
if (!$AzureSigningMetadata -and ($SignToolPath -or $AzureSigningDlib)) {
    throw '-SignToolPath and -AzureSigningDlib require -AzureSigningMetadata.'
}

$resolvedKey = (Resolve-Path -LiteralPath $KeyFile).Path
$isDpapi = $resolvedKey.EndsWith('.dpapi', [StringComparison]::OrdinalIgnoreCase)
if (!$TestIdentity -and !$isDpapi) {
    throw 'Normal release builds require a DPAPI-encrypted .dpapi key file.'
}

# Parse both release and test public keys from feed.rs so keys cannot be mixed.
$source = Get-Content -Raw -LiteralPath "$PSScriptRoot\..\crates\screenz\src\update\feed.rs"
$relMatch = [regex]::Match($source, '#\[cfg\(not\(feature\s*=\s*"setup-test"\)\)\]\s*const\s+PUBLIC_KEY:\s*&str\s*=\s*"([0-9A-Fa-f]{128})";')
$testMatch = [regex]::Match($source, '#\[cfg\(feature\s*=\s*"setup-test"\)\]\s*const\s+PUBLIC_KEY:\s*&str\s*=\s*"([0-9A-Fa-f]{128})";')
if (!$relMatch.Success -or !$testMatch.Success) {
    throw 'Could not parse release and test public keys from feed.rs.'
}
$releasePub = $relMatch.Groups[1].Value.ToUpperInvariant()
$testPub = $testMatch.Groups[1].Value.ToUpperInvariant()
if ($releasePub -eq $testPub) {
    throw 'Release and test public keys in feed.rs must be distinct.'
}

$key = [Security.Cryptography.ECDsa]::Create()
$pkcs8 = $null
$pemChars = $null
try {
    if ($isDpapi) {
        $enc = [IO.File]::ReadAllBytes($resolvedKey)
        $pkcs8 = [Security.Cryptography.ProtectedData]::Unprotect(
            $enc,
            $null,
            [Security.Cryptography.DataProtectionScope]::CurrentUser
        )
        $read = 0
        $key.ImportPkcs8PrivateKey($pkcs8, [ref]$read)
        if ($read -ne $pkcs8.Length) { throw 'Unexpected trailing bytes in DPAPI key.' }
        [Array]::Clear($pkcs8, 0, $pkcs8.Length)
    } else {
        $pemBytes = [IO.File]::ReadAllBytes($resolvedKey)
        try {
            $pemChars = [Text.Encoding]::UTF8.GetChars($pemBytes)
            $key.ImportFromPem($pemChars)
        } finally {
            [Array]::Clear($pemBytes, 0, $pemBytes.Length)
            if ($null -ne $pemChars) { [Array]::Clear($pemChars, 0, $pemChars.Length) }
        }
    }

    $q = $key.ExportParameters($false).Q
    if ($key.KeySize -ne 256 -or $q.X.Length -ne 32 -or $q.Y.Length -ne 32) {
        throw 'Expected a P-256 signing key.'
    }
    $public = [Convert]::ToHexString([byte[]]($q.X + $q.Y)).ToUpperInvariant()
    if (!$TestIdentity) {
        if ($public -eq $testPub) { throw 'Refusing to sign a normal release build with the test key.' }
        if ($public -ne $releasePub) { throw 'Signing key does not match the release public key in feed.rs.' }
        $expectedPub = $releasePub
    } else {
        if ($public -eq $releasePub) { throw 'Refusing to sign a test build with the release key.' }
        if ($public -ne $testPub) { throw 'Signing key does not match the test public key in feed.rs.' }
        $expectedPub = $testPub
    }

    $buildParams = @{ TestIdentity = $TestIdentity.IsPresent }
    if ($AzureSigningMetadata) {
        $buildParams.AzureSigningMetadata = $AzureSigningMetadata
        if ($SignToolPath) { $buildParams.SignToolPath = $SignToolPath }
        if ($AzureSigningDlib) { $buildParams.AzureSigningDlib = $AzureSigningDlib }
    }
    & "$PSScriptRoot\build.ps1" @buildParams
    $version = (Select-String -Path "$PSScriptRoot\..\Cargo.toml" -Pattern '^version = "(\d+\.\d+\.\d+)"$').Matches.Groups[1].Value
    $out = "$PSScriptRoot\..\dist"
    $file = "Screenz-Setup-$version.exe"
    if ($TestIdentity) {
        $out = "$PSScriptRoot\..\target\test-setup"
        Copy-Item -LiteralPath "$out\Screenz Test-Setup-$version.exe" -Destination "$out\$file"
    }
    $exe = Get-Item -LiteralPath "$out\$file"
    if ($exe.Length -gt 32MB) { throw 'Setup exceeds 32 MiB.' }
    $manifest = [ordered]@{
        version = $version
        file    = $file
        size    = $exe.Length
        sha256  = (Get-FileHash -LiteralPath $exe.FullName -Algorithm SHA256).Hash
        notes   = $Notes
    }
    $bytes = [Text.Encoding]::UTF8.GetBytes(($manifest | ConvertTo-Json -Compress))
    $sig = $key.SignData(
        $bytes,
        [Security.Cryptography.HashAlgorithmName]::SHA256,
        [Security.Cryptography.DSASignatureFormat]::IeeeP1363FixedFieldConcatenation
    )
    if ($sig.Length -ne 64) { throw 'Unexpected ECDSA P-256 signature length.' }

    # Independently verify the signature against the public key parsed from feed.rs.
    $pubRaw = [Convert]::FromHexString($expectedPub)
    $pt = [Security.Cryptography.ECPoint]::new()
    $pt.X = [byte[]]$pubRaw[0..31]
    $pt.Y = [byte[]]$pubRaw[32..63]
    $pubParams = [Security.Cryptography.ECParameters]::new()
    $pubParams.Curve = [Security.Cryptography.ECCurve+NamedCurves]::nistP256
    $pubParams.Q = $pt
    $verifier = [Security.Cryptography.ECDsa]::Create($pubParams)
    try {
        $verified = $verifier.VerifyData(
            $bytes,
            $sig,
            [Security.Cryptography.HashAlgorithmName]::SHA256,
            [Security.Cryptography.DSASignatureFormat]::IeeeP1363FixedFieldConcatenation
        )
        if (!$verified) { throw 'Signature verification against feed.rs public key failed.' }
    } finally {
        $verifier.Dispose()
    }

    $latestPath = "$out\latest.json"
    $sigPath = "$out\latest.json.sig"
    [IO.File]::WriteAllBytes($latestPath, $bytes)
    [IO.File]::WriteAllBytes($sigPath, $sig)
    & "$PSScriptRoot\check-privacy.ps1" -Path @($latestPath)
} finally {
    if ($null -ne $pkcs8) { [Array]::Clear($pkcs8, 0, $pkcs8.Length) }
    if ($null -ne $pemChars) { [Array]::Clear($pemChars, 0, $pemChars.Length) }
    $key.Dispose()
}
