# Builds EdgeDrop with the Rust GNU toolchain + WinLibs MinGW (no Visual Studio needed).
#   .\build.ps1                    -> release build: target\release\edgedrop.exe
#   .\build.ps1 test               -> run the test suite
#   .\build.ps1 debug              -> debug build
#   .\build.ps1 publish <folder>   -> release build, then put edgedrop.exe + latest.json (+ .sig)
#                                     into <folder>: an update feed. Point EdgeDrop's update
#                                     source (Updates & about -> Update source...) at that folder
#                                     (OneDrive/Dropbox/NAS) or upload the files to any https
#                                     server. Paired PCs then update themselves.
#                                     Signing: set $env:EDGEDROP_SIGNING_KEY first (see README).
param([string]$what = "release", [string]$dest = "")

$mingw = Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet\Packages" -Directory -Filter "BrechtSanders.WinLibs*" -ErrorAction SilentlyContinue |
    Select-Object -First 1 | ForEach-Object { Join-Path $_.FullName "mingw64\bin" }
if ($mingw -and (Test-Path "$mingw\as.exe")) {
    $env:Path = "$env:USERPROFILE\.cargo\bin;$mingw;" + $env:Path
} elseif (Get-Command as.exe -ErrorAction SilentlyContinue) {
    $env:Path = "$env:USERPROFILE\.cargo\bin;" + $env:Path   # binutils already on PATH (CI, MSYS2)
} else {
    Write-Error "MinGW not found. Install it with: winget install BrechtSanders.WinLibs.POSIX.UCRT"
    exit 1
}

function Publish([string]$dest) {
    if (-not $dest) { Write-Error "usage: .\build.ps1 publish <folder>"; exit 1 }
    cargo build --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $exe = "target\release\edgedrop.exe"
    $version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
    $reported = (& $exe --version | Out-String).Trim()
    if ($reported -ne "edgedrop $version") { Write-Error "the exe says '$reported', Cargo.toml says $version"; exit 1 }

    New-Item -ItemType Directory -Force $dest | Out-Null
    $dest = (Resolve-Path $dest).Path
    $tmp = Join-Path $dest "edgedrop.exe.tmp"
    Copy-Item $exe $tmp -Force
    $sig = ""
    if ($env:EDGEDROP_SIGNING_KEY) {
        $sig = (& $exe --sign-release $tmp $version | Out-String).Trim()
        Remove-Item "$tmp.sig" -ErrorAction SilentlyContinue
        if ($LASTEXITCODE -ne 0 -or $sig.Length -ne 128) { Write-Error "signing failed: $sig"; exit 1 }
    } elseif (Test-Path release-key.pub) {
        $msg = "release-key.pub is set, so installed copies only accept signed updates, but EDGEDROP_SIGNING_KEY is not set."
        if ($env:EDGEDROP_REQUIRE_SIGNED -eq "true") { Write-Error $msg; exit 1 }
        Write-Warning "$msg Publishing unsigned (they will refuse it)."
    }
    $sha = (Get-FileHash $tmp -Algorithm SHA256).Hash.ToLower()
    $size = (Get-Item $tmp).Length

    # The exe first, latest.json last: a PC that reads the feed meanwhile sees the old
    # manifest, gets a checksum mismatch and simply tries again later.
    Move-Item $tmp (Join-Path $dest "edgedrop.exe") -Force
    $sigFile = Join-Path $dest "edgedrop.exe.sig"
    if ($sig) { [IO.File]::WriteAllText($sigFile, $sig) } else { Remove-Item $sigFile -ErrorAction SilentlyContinue }
    $manifest = [ordered]@{ version = $version; sha256 = $sha; size = $size }
    if ($sig) { $manifest.sig = $sig }
    $json = $manifest | ConvertTo-Json
    [IO.File]::WriteAllText((Join-Path $dest "latest.json.tmp"), $json, (New-Object Text.UTF8Encoding $false))
    Move-Item (Join-Path $dest "latest.json.tmp") (Join-Path $dest "latest.json") -Force
    Write-Host "Published EdgeDrop $version to $dest $(if ($sig) { '(signed)' } else { '(unsigned)' })"
}

Push-Location $PSScriptRoot
try {
    switch ($what) {
        "test"    { cargo test }
        "debug"   { cargo build }
        "publish" { Publish $dest }
        default   { cargo build --release }
    }
    exit $LASTEXITCODE
} finally {
    Pop-Location
}
