param([Parameter(Mandatory=$true)][string]$Crate, [string]$Config = '')
$env:TEMP = 'C:\Users\GBZ\AppData\Local\Temp\opencode'
$env:TMP = 'C:\Users\GBZ\AppData\Local\Temp\opencode'
$env:CARGO_TARGET_DIR = 'C:\Users\GBZ\AppData\Local\Temp\opencode\core-target'
$env:CARGO_BUILD_JOBS = '1'
$env:CARGO_INCREMENTAL = '0'
$env:CARGO_NET_OFFLINE = 'true'
Set-Location 'E:\zephyra-workspace\ZephyraCore'
if (-not $Config) {
    $Config = if ($Crate -eq 'zephyra-core') { '.cargo/mutants.toml' } else { ".cargo/mutants/$Crate.toml" }
}
$log = "mut-$Crate.log"
# Always start from a clean outcomes set so partial/resumed runs can't be
# mistaken for a complete campaign.
Remove-Item -Recurse -Force "mutants.out/$Crate" -ErrorAction SilentlyContinue
"=== START $Crate $(Get-Date -Format o)" | Set-Content -Path $log
# Copied source tree + -j 1: each mutant lives in a unique temp path so cargo
# always recompiles it (verified: --in-place leaves stale target fingerprints
# after restoring the source, producing false survivors). -j 1 prevents two
# mutants from overwriting the same test binary in the shared target dir.
cargo mutants -p $Crate --config $Config -j 1 --jobserver-tasks 1 --minimum-test-timeout 600 --build-timeout 600 >> $log 2>&1
$code = $LASTEXITCODE
"=== END $Crate exit=$code $(Get-Date -Format o)" | Add-Content -Path $log
Write-Output "$Crate exit=$code"
