#Requires -Version 7.0
param([switch]$TestIdentity,[switch]$Render)
$ErrorActionPreference = 'Stop'
if ($Render -and !$TestIdentity) {throw 'Render requires the test identity'}
Push-Location (Split-Path $PSScriptRoot)
$oldIcon=$env:SCREENZ_ICON_OUT
$oldRustflags=$env:CARGO_ENCODED_RUSTFLAGS
$privacyDir=$null
try {
    $commit=git rev-parse HEAD
    if($LASTEXITCODE -or $commit -notmatch '^[0-9a-f]{40}$'){throw 'Cannot identify source commit.'}
    $changes=git status --porcelain --untracked-files=normal
    if($LASTEXITCODE -or $changes){throw 'Commit the source changes before packaging.'}
    $iscc=Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 7\ISCC.exe'
    if (!(Test-Path -LiteralPath $iscc)){throw 'Install the official Inno Setup 7 compiler for the current user.'}
    $version=(Select-String -Path Cargo.toml -Pattern '^version = "(\d+\.\d+\.\d+)"$').Matches.Groups[1].Value
    if (!$version){throw 'Missing workspace version'}
    $root=(Get-Location).Path
    $notices=Join-Path $root 'THIRD-PARTY-NOTICES.txt'
    if (!(Test-Path -LiteralPath $notices)){throw 'Missing THIRD-PARTY-NOTICES.txt'}
    $license=Join-Path $root 'LICENSE'
    if (!(Test-Path -LiteralPath $license)){throw 'Missing LICENSE'}
    $rustcVer=(rustc --version).Trim()
    if ($LASTEXITCODE -or $rustcVer -notmatch '^rustc \d+\.\d+\.\d+\s+\([0-9a-f]+\s+\d{4}-\d{2}-\d{2}\)$'){
        throw "Cannot identify rustc version: $rustcVer"
    }
    $noticesRustc=Select-String -LiteralPath $notices -Pattern '^Toolchain:\s*(rustc .+)$'
    if (!$noticesRustc){throw 'THIRD-PARTY-NOTICES.txt is missing a Toolchain version line.'}
    $expectedRustc=$noticesRustc.Matches[0].Groups[1].Value.Trim()
    if ($rustcVer -ne $expectedRustc){
        throw "Toolchain mismatch: active '$rustcVer' does not match '$expectedRustc' in THIRD-PARTY-NOTICES.txt."
    }
    $name='Screenz'
    $out=Join-Path $root 'dist'
    $cargoArgs=@('build','-j','1','--locked','--release','-p','screenz','-p','screenz-cli')
    $defines=@("-DVersion=$version","-DCommit=$commit")
    if ($TestIdentity){
        $name='Screenz Test'
        $out=Join-Path $root 'target\test-setup'
        $defines+='-DTestIdentity'
        $legacy=Join-Path $out 'legacy\screenz.exe'
        if(Test-Path -LiteralPath $legacy){
            $defines+=@("-DOldExe=$legacy","-DOldHash=$((Get-FileHash -LiteralPath $legacy).Hash)")
        }
        $cargoArgs+=@('--features','screenz/setup-test,screenz-cli/setup-test')
    }
    if ($Render){$defines+="-DRenderDir=$out"}
    $null=New-Item -ItemType Directory -Force -Path $out
    $env:SCREENZ_ICON_OUT=Join-Path $root "target\$name.ico"

    # Strip local build paths and PDB path while keeping .cargo/config.toml flags.
    # rustc applies the last matching --remap-path-prefix, so put the general USERPROFILE remap first.
    $cargoHome=if ($env:CARGO_HOME){$env:CARGO_HOME}else{Join-Path $env:USERPROFILE '.cargo'}
    $rustupHome=if ($env:RUSTUP_HOME){$env:RUSTUP_HOME}else{Join-Path $env:USERPROFILE '.rustup'}
    $sysroot=(rustc --print sysroot).Trim()
    $flags=@(
        '-C','target-feature=+crt-static',
        '-C','link-arg=/DEPENDENTLOADFLAG:0x800',
        '-C','link-arg=/PDBALTPATH:screenz.pdb'
    )
    if ($env:USERPROFILE){
        $flags+="--remap-path-prefix=$($env:USERPROFILE)=/home"
    }
    $flags+=@(
        "--remap-path-prefix=$cargoHome=/cargo",
        "--remap-path-prefix=$rustupHome=/rustup",
        "--remap-path-prefix=$root=/src"
    )
    if ($sysroot -and !$sysroot.StartsWith($rustupHome, [StringComparison]::OrdinalIgnoreCase)){
        $flags+="--remap-path-prefix=$sysroot=/rustc-sysroot"
    }
    $env:CARGO_ENCODED_RUSTFLAGS=$flags -join ([char]0x1f)

    cargo @cargoArgs
    if($LASTEXITCODE){throw 'Release build failed'}
    $binary=Get-Item 'target\release\screenz.exe'
    if($binary.VersionInfo.ProductVersion -ne $version -or $binary.VersionInfo.ProductName -ne $name){throw 'Incorrect executable identity'}
    if ($binary.VersionInfo.Comments -ne "Commit $commit"){throw 'Executable commit mismatch.'}
    $cliBinary=Get-Item 'target\release\screenz-cli.exe'
    if($cliBinary.VersionInfo.ProductVersion -ne $version -or $cliBinary.VersionInfo.ProductName -ne $name){throw 'Incorrect CLI executable identity'}
    if ($cliBinary.VersionInfo.Comments -ne "Commit $commit"){throw 'CLI executable commit mismatch.'}
    & "$PSScriptRoot\check-imports.ps1" -Binary $binary.FullName
    & "$PSScriptRoot\check-imports.ps1" -Binary $cliBinary.FullName
    & "$PSScriptRoot\check-privacy.ps1" -Path @($binary.FullName, $cliBinary.FullName, $notices, $license) -CheckPdb -CheckVersionInfo
    & "$PSScriptRoot\art.ps1" -IconFile $env:SCREENZ_ICON_OUT
    & $iscc -Q @defines "-O$out" installer\Screenz.iss
    if($LASTEXITCODE){throw 'Setup compilation failed'}
    $setup=Get-Item (Join-Path $out "$name-Setup-$version.exe")
    if (!$setup.VersionInfo.FileDescription.Contains($commit)){throw 'Setup commit mismatch.'}

    # Verify privacy of the setup, its version resources, and the uncompressed setup content.
    $privacyDir=Join-Path $root "target\privacy-check-$PID"
    $null=New-Item -ItemType Directory -Force -Path $privacyDir
    $uncompressedDefines=$defines + '-DNoCompress'
    & $iscc -Q @uncompressedDefines "-O$privacyDir" installer\Screenz.iss
    if($LASTEXITCODE){throw 'Uncompressed setup privacy check build failed'}
    $uncompressedSetup=Join-Path $privacyDir "$name-Setup-$version.exe"
    $setupCheckPaths=@($uncompressedSetup)
    $latestPath=Join-Path $out 'latest.json'
    if (Test-Path -LiteralPath $latestPath){
        $setupCheckPaths+=$latestPath
    }
    & "$PSScriptRoot\check-privacy.ps1" -Path $setupCheckPaths -IsSetup -CheckVersionInfo
    & "$PSScriptRoot\check-privacy.ps1" -Path @($setup.FullName) -IsSetup -CompressedSetup -CheckVersionInfo

    $changes=git status --porcelain --untracked-files=normal
    if($LASTEXITCODE -or $changes -or (git rev-parse HEAD) -ne $commit){throw 'Source changed during packaging.'}
    $hash=(Get-FileHash -LiteralPath $setup.FullName -Algorithm SHA256).Hash
    "$hash  $($setup.Name)" | Set-Content -LiteralPath "$($setup.FullName).sha256" -Encoding ascii
    "$hash  $($setup.FullName)"
} finally {
    if ($privacyDir -and (Test-Path -LiteralPath $privacyDir)){
        Remove-Item -LiteralPath $privacyDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    $env:SCREENZ_ICON_OUT=$oldIcon
    if ($null -eq $oldRustflags){
        Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
    } else {
        $env:CARGO_ENCODED_RUSTFLAGS=$oldRustflags
    }
    Pop-Location
}
