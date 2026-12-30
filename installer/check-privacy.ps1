#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string[]]$Path,
    [switch]$IsSetup,
    [switch]$CompressedSetup,
    [switch]$CheckPdb,
    [switch]$CheckVersionInfo
)
$ErrorActionPreference = 'Stop'

$root = (Split-Path $PSScriptRoot)
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }

$literals = [Collections.Generic.List[object]]::new()
foreach ($pair in @(
    @('username', $env:USERNAME),
    @('computer name', $env:COMPUTERNAME),
    @('user profile', $env:USERPROFILE),
    @('cargo home', $cargoHome),
    @('rustup home', $rustupHome),
    @('workspace path', $root),
    @('workspace posix path', ($root -replace '\\', '/'))
)) {
    $val = $pair[1]
    if ($val -and $val.Length -ge 3) {
        $literals.Add([pscustomobject]@{ Label = $pair[0]; Value = $val })
    }
}

function Redact([string]$s) {
    $out = $s
    foreach ($v in @($env:USERNAME, $env:COMPUTERNAME)) {
        if ($v -and $v.Length -ge 3) {
            $out = [regex]::Replace($out, [regex]::Escape($v), '<REDACTED>', 'IgnoreCase')
        }
    }
    $out
}

$asciiRunsRx = [regex]::new('[\x20-\x7E]{5,}', 'Compiled')
$u16RunsRx = [regex]::new('(?:[\x20-\x7E]\x00){5,}', 'Compiled')
$emailRx = [regex]::new('[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}', 'Compiled')
$driveRx = [regex]::new('[A-Za-z]:\\[A-Za-z0-9_.~$-][^\s"''<>|?*\x00-\x1f]{1,}', 'Compiled')
$posixDriveRx = [regex]::new('[A-Za-z]:/(?:Users|Dev|Program|Documents)[^\s"''<>|?*\x00-\x1f]*', 'Compiled,IgnoreCase')
$pdbPathRx = [regex]::new('(?:[A-Za-z]:\\|\\\\|/)[^\s"''<>|?*\x00-\x1f]*\.pdb\b', 'Compiled,IgnoreCase')

function Test-AllowedDrivePath([string]$m, [bool]$setupMode) {
    # Standard Windows System32 fallback literal in update.rs (may be adjacent to another .rdata literal).
    if ($m.StartsWith('C:\Windows\System32', [StringComparison]::OrdinalIgnoreCase)) { return $true }
    if ($setupMode) {
        # Upstream Inno Setup 7 stub literals.
        if ($m.StartsWith('C:\Coding\Is\', [StringComparison]::OrdinalIgnoreCase)) { return $true }
        if ($m.Equals('x:\dirname', [StringComparison]::OrdinalIgnoreCase)) { return $true }
    }
    return $false
}

# The setup file of Inno Setup holds LZMA-compressed parts (the setup header and the inner setup
# program), also in a build with -DNoCompress, because Screenz.iss does not set
# InternalCompressLevel. Compressed bytes look random, and a short run such as "t:\$Kd" can match
# the generic drive pattern by chance. A chance match is short, has one segment after the drive
# and is in the ASCII scan. Only a match of that shape is a note and not a finding.
# These stay findings: a match of more than 12 characters, a match with a second segment, a match
# that a space follows (the start of a path with a space in a folder name), and each match in the
# UTF-16 scan.
# The literal checks (user name, computer name, profile, cargo, rustup and workspace paths) do
# not use this pattern. They find readable text only, not text inside the compressed parts.
$noiseMaxLength = 12
function Test-DrivePatternNoise([string]$text, [Text.RegularExpressions.Match]$m) {
    if ($m.Length -gt $noiseMaxLength) { return $false }
    if ($m.Value.IndexOfAny([char[]]@('\', '/'), 3) -ge 0) { return $false }
    $next = $m.Index + $m.Length
    if ($next -lt $text.Length -and $text[$next] -eq [char]32) { return $false }
    return $true
}

function Test-Text([string]$text, [string]$source, [bool]$setupMode, [bool]$noiseRule, [Collections.Generic.List[string]]$hits) {
    foreach ($lit in $literals) {
        if ($text.IndexOf($lit.Value, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            $hits.Add("$source contains $($lit.Label)")
        }
    }
    foreach ($m in $emailRx.Matches($text)) {
        $hits.Add("$source contains email: $(Redact $m.Value)")
    }
    foreach ($m in $driveRx.Matches($text)) {
        if (Test-AllowedDrivePath $m.Value $setupMode) { continue }
        if ($noiseRule -and (Test-DrivePatternNoise $text $m)) {
            Write-Host "Privacy check note: $source has a short one-segment drive pattern, not counted: $(Redact $m.Value)"
            continue
        }
        $hits.Add("$source contains local path: $(Redact $m.Value)")
    }
    foreach ($m in $posixDriveRx.Matches($text)) {
        $hits.Add("$source contains local path: $(Redact $m.Value)")
    }
    foreach ($m in $pdbPathRx.Matches($text)) {
        $hits.Add("$source contains PDB path: $(Redact $m.Value)")
    }
}

$hits = [Collections.Generic.List[string]]::new()
$latin1 = [Text.Encoding]::Latin1

foreach ($item in $Path) {
    $full = (Resolve-Path -LiteralPath $item).Path
    $bytes = [IO.File]::ReadAllBytes($full)
    $raw = $latin1.GetString($bytes)
    $name = Split-Path -Leaf $full
    # The setup rules apply to the setup program only, not to a text file such as latest.json.
    $setupFile = $IsSetup.IsPresent -and $name.EndsWith('.exe', [StringComparison]::OrdinalIgnoreCase)

    # Direct case-insensitive substring check for dynamic literals in ASCII and UTF-16LE.
    foreach ($lit in $literals) {
        if ($raw.IndexOf($lit.Value, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            $hits.Add("$name (ASCII) contains $($lit.Label)")
        }
        $u16Needle = $latin1.GetString([Text.Encoding]::Unicode.GetBytes($lit.Value))
        if ($raw.IndexOf($u16Needle, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            $hits.Add("$name (UTF-16) contains $($lit.Label)")
        }
    }

    if (!$CompressedSetup) {
        # Scan printable ASCII runs.
        $asciiSb = [Text.StringBuilder]::new()
        foreach ($m in $asciiRunsRx.Matches($raw)) {
            [void]$asciiSb.Append($m.Value)
            [void]$asciiSb.Append("`n")
        }
        Test-Text ($asciiSb.ToString()) "$name (ASCII)" $setupFile $setupFile $hits

        # Scan printable UTF-16LE runs (both alignments are matched naturally by regex).
        $u16Sb = [Text.StringBuilder]::new()
        foreach ($m in $u16RunsRx.Matches($raw)) {
            $slice = [Text.Encoding]::Unicode.GetString($bytes, $m.Index, $m.Length)
            [void]$u16Sb.Append($slice)
            [void]$u16Sb.Append("`n")
        }
        # No noise rule here: a chance match in UTF-16 needs five zero bytes at fixed places.
        Test-Text ($u16Sb.ToString()) "$name (UTF-16)" $setupFile $false $hits
    }

    # Verify CodeView RSDS PDB entry has no directory path.
    if ($CheckPdb) {
        $pos = 0
        while (($idx = $raw.IndexOf('RSDS', $pos, [StringComparison]::Ordinal)) -ge 0) {
            if ($idx + 25 -lt $bytes.Length) {
                $end = [Array]::IndexOf($bytes, [byte]0, $idx + 24, [Math]::Min(512, $bytes.Length - ($idx + 24)))
                if ($end -gt $idx + 24) {
                    $pdb = [Text.Encoding]::ASCII.GetString($bytes, $idx + 24, $end - ($idx + 24))
                    if ($pdb -match '\.pdb$' -and ($pdb.Contains('\') -or $pdb.Contains('/'))) {
                        $hits.Add("$name RSDS PDB path is not bare: $(Redact $pdb)")
                    }
                }
            }
            $pos = $idx + 4
        }
    }

    if ($CheckVersionInfo) {
        $vi = [Diagnostics.FileVersionInfo]::GetVersionInfo($full)
        $fields = @(
            $vi.Comments, $vi.CompanyName, $vi.FileDescription, $vi.FileVersion,
            $vi.InternalName, $vi.LegalCopyright, $vi.LegalTrademarks, $vi.OriginalFilename,
            $vi.PrivateBuild, $vi.ProductName, $vi.ProductVersion, $vi.SpecialBuild
        ) -join "`n"
        Test-Text $fields "$name (VersionInfo)" $false $false $hits
    }
}

if ($hits.Count -gt 0) {
    $unique = $hits | Select-Object -Unique | Select-Object -First 20
    throw ("Privacy check failed:`n  " + ($unique -join "`n  "))
}
Write-Host "Privacy check passed: $(($Path | ForEach-Object { Split-Path -Leaf $_ }) -join ', ')"
