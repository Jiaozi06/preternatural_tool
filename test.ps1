param([string]$ManifestTool = 'mt.exe', [switch]$InputTest)

$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
try {
    $mt = (Get-Command $ManifestTool -CommandType Application).Source
    $features = @()
    if ($InputTest) { $features = @('--features', 'input-test') }
    $messages = cargo +stable-x86_64-pc-windows-msvc test --release --locked --no-run --message-format=json-render-diagnostics @features
    if ($LASTEXITCODE -ne 0) { throw 'Test build failed.' }
    $tests = @($messages | ConvertFrom-Json | Where-Object {
        $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.executable
    })
    if (!$tests.Count) { throw 'No test executables found.' }

    # winresource also embeds the application's UAC manifest in Cargo test binaries.
    # Only change disposable copies of the test harness, never the shipped EXE.
    $manifest = Get-Content -Raw -LiteralPath assets/app.manifest
    foreach ($test in $tests) {
        $copy = "$($test.executable).$PID.tests.exe"
        $xml = "$copy.manifest"
        try {
            Copy-Item -LiteralPath $test.executable -Destination $copy
            [IO.File]::WriteAllText($xml, $manifest.Replace('requireAdministrator', 'asInvoker'))
            & $mt -nologo -manifest $xml "-outputresource:$copy;#1"
            if ($LASTEXITCODE -ne 0) { throw 'Test manifest preparation failed.' }
            & $copy | Out-Host
            if ($LASTEXITCODE -ne 0) { throw 'Tests failed.' }
        } finally {
            Remove-Item -LiteralPath $xml, $copy -ErrorAction SilentlyContinue
        }
    }
} finally {
    Pop-Location
}
