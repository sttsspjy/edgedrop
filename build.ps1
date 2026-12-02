# Builds EdgeDrop with the Rust GNU toolchain + WinLibs MinGW (no Visual Studio needed).
#   .\build.ps1            -> release build: target\release\edgedrop.exe
#   .\build.ps1 test       -> run the test suite
#   .\build.ps1 debug      -> debug build
param([string]$what = "release")

$mingw = Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet\Packages" -Directory -Filter "BrechtSanders.WinLibs*" -ErrorAction SilentlyContinue |
    Select-Object -First 1 | ForEach-Object { Join-Path $_.FullName "mingw64\bin" }
if (-not $mingw -or -not (Test-Path "$mingw\as.exe")) {
    Write-Error "MinGW not found. Install it with: winget install BrechtSanders.WinLibs.POSIX.UCRT"
    exit 1
}
$env:Path = "$env:USERPROFILE\.cargo\bin;$mingw;" + $env:Path

Push-Location $PSScriptRoot
try {
    switch ($what) {
        "test"  { cargo test }
        "debug" { cargo build }
        default { cargo build --release }
    }
    exit $LASTEXITCODE
} finally {
    Pop-Location
}
