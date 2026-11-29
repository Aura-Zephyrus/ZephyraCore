$env:TEMP = 'C:\Users\GBZ\AppData\Local\Temp\opencode'
$env:TMP = 'C:\Users\GBZ\AppData\Local\Temp\opencode'
$env:CARGO_TARGET_DIR = 'C:\Users\GBZ\AppData\Local\Temp\opencode\core-target'
$env:CARGO_BUILD_JOBS = '1'
$env:CARGO_INCREMENTAL = '0'
$env:CARGO_NET_OFFLINE = 'true'
Set-Location 'E:\zephyra-workspace\ZephyraCore'

# Priority order: small pure-logic crates first, then medium, then large.
# master config for core; per-crate configs for the rest.
$crates = @(
    @{ n = 'zephyra-app-config'; c = '.cargo/mutants/zephyra-app-config.toml' },
    @{ n = 'zephyra-style'; c = '.cargo/mutants/zephyra-style.toml' },
    @{ n = 'zephyra-ext'; c = '.cargo/mutants/zephyra-ext.toml' },
    @{ n = 'zephyra-window'; c = '.cargo/mutants/zephyra-window.toml' },
    @{ n = 'zephyra-render-ext'; c = '.cargo/mutants/zephyra-render-ext.toml' },
    @{ n = 'zstyle-compile'; c = '.cargo/mutants/zstyle-compile.toml' },
    @{ n = 'zephyra-fx'; c = '.cargo/mutants/zephyra-fx.toml' },
    @{ n = 'zephyra-bezier'; c = '.cargo/mutants/zephyra-bezier.toml' },
    @{ n = 'zephyra-core'; c = '.cargo/mutants.toml' },
    @{ n = 'zephyra-platform'; c = '.cargo/mutants/zephyra-platform.toml' },
    @{ n = 'zephyra-platform-win'; c = '.cargo/mutants/zephyra-platform-win.toml' },
    @{ n = 'zephyra-platform-linux'; c = '.cargo/mutants/zephyra-platform-linux.toml' },
    @{ n = 'zephyra-winit-input'; c = '.cargo/mutants/zephyra-winit-input.toml' },
    @{ n = 'zephyra-dcomp'; c = '.cargo/mutants/zephyra-dcomp.toml' },
    @{ n = 'zephyra-uia'; c = '.cargo/mutants/zephyra-uia.toml' },
    @{ n = 'zephyra-ext-wgpu'; c = '.cargo/mutants/zephyra-ext-wgpu.toml' },
    @{ n = 'zephyra-vulkan'; c = '.cargo/mutants/zephyra-vulkan.toml' },
    @{ n = 'zypui'; c = '.cargo/mutants/zypui.toml' },
    @{ n = 'zephyra-camera'; c = '.cargo/mutants/zephyra-camera.toml' },
    @{ n = 'zypui-compile'; c = '.cargo/mutants/zypui-compile.toml' },
    @{ n = 'zephyra-winit'; c = '.cargo/mutants/zephyra-winit.toml' },
    @{ n = 'zephyra-media'; c = '.cargo/mutants/zephyra-media.toml' },
    @{ n = 'zephyra-svg-anim'; c = '.cargo/mutants/zephyra-svg-anim.toml' },
    @{ n = 'zephyra-winit-d3d12'; c = '.cargo/mutants/zephyra-winit-d3d12.toml' }
)

# CI NOTE: a shared CARGO_TARGET_DIR makes two concurrent mutant jobs interfere
# with each other's build artifacts; under load that can turn a killed mutant into
# a reported "survived" (false survivor) or a false Timeout. Isolate per-crate
# target dirs (or run -j 1) in CI before trusting this gate's red result. The 600s
# floor below only removes lock-contention Timeouts - it never excludes a mutant.
$results = @()
$failed = @()
$gate = 0
foreach ($e in $crates) {
    $c = $e.n
    $log = "mut-$c.log"
    "=== START $c $(Get-Date -Format o)" | Set-Content -Path $log
    # Two parallel mutants share one CARGO_TARGET_DIR; under this box's load the
    # test phase can wait minutes on the build-dir lock. 600s floor removes only
    # these false Timeouts - no mutant is excluded or skipped.
    cargo mutants -p $c --config $e.c -j 2 --jobserver-tasks 2 --minimum-test-timeout 600 >> $log 2>&1
    $code = $LASTEXITCODE
    "=== END $c exit=$code $(Get-Date -Format o)" | Add-Content -Path $log
    $results += "$c exit=$code"
    Write-Output "$c exit=$code"
    if ($code -ne 0) {
        $failed += "$c exit=$code"
        $gate = $code
    }
}
$results | Set-Content mut-summary.txt
if ($failed.Count -gt 0) {
    Write-Output "MUTATION GATE FAILED: $($failed -join '; ')"
    exit $gate
}
Write-Output "ALL DONE"
exit 0
