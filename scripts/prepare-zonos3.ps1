# prepare-zonos3.ps1 - prepares the pinned ZONOS3-Mini upstream tree consumed
# by the zonos3-rs native build (crates/zonos3-sys reads ZONOS3_UPSTREAM).
#
# Reproduces the vendor layout from zonos3-rs docs/ru/guide.md
# ("vendor tree and patches") for the published v0.2.0:
#   - patch repo: https://github.com/ttsbard/zonos3-rs.git @ c6f06316... (v0.2.0)
#   - core:       https://github.com/Zyphra/ZONOS3-Mini @ 9d9dfaae...
#     with submodules servers/ggml/ggml and third_party/zyphra-textnorm
#   - patches 0002, 0003, 0004 applied to the core from the patch repo;
#     order matters (0004 sits on context created by 0002), 0001 is
#     intentionally not applied
#   - the app-local scripts/zonos3-avx2.patch applied after them: for MSVC x64
#     it pins ggml-cpu to the AVX2 baseline (GGML_NATIVE OFF, AVX2/AVX ON,
#     AVX512 + variants, AVX_VNNI and AMX OFF) and fails configure if AVX512
#     flags remain - the CI artifact crashed with 0xc000001d (illegal
#     instruction) on hosts without AVX512 while GGML_NATIVE built for the
#     configure host
#
# The script never deletes anything and is safe to re-run: already prepared
# repos are reused (fetch is skipped when the pinned SHA is already checked
# out, a fully patched tree is detected by staging the expected post-patch
# state in a temporary index and comparing the working tree against it, so a
# partially patched tree resumes at the first unapplied patch). Every git
# call runs with -c core.autocrlf=false; any git failure aborts the script.
#
# The core is prepared in <Destination>\ZONOS3-Mini-avx2: the -avx2 suffix
# moves with the patch set, so trees prepared by older script revisions are
# left intact and the changed ZONOS3_UPSTREAM value triggers the zonos3-sys
# rebuild (it declares cargo:rerun-if-env-changed=ZONOS3_UPSTREAM).
#
# Sets $env:ZONOS3_UPSTREAM to the prepared <core>/servers/ggml directory and,
# when running on GitHub Actions, appends it to $env:GITHUB_ENV. Outside of
# Actions dot-source the script to export the variable into the current shell:
#   . .\scripts\prepare-zonos3.ps1
#
# Usage:
#   .\scripts\prepare-zonos3.ps1                       # cache in %TEMP%\zonos3-upstream
#   .\scripts\prepare-zonos3.ps1 -Destination C:\zt    # short path, recommended on CI runners

param(
    [string]$Destination = (Join-Path ([System.IO.Path]::GetTempPath()) 'zonos3-upstream')
)

$ErrorActionPreference = 'Stop'

$PatchRepoUrl = 'https://github.com/ttsbard/zonos3-rs.git'
$PatchRepoSha = 'c6f06316b32e8ce2eec35f8682185c9e0a0e4d9c' # v0.2.0
$CoreRepoUrl = 'https://github.com/Zyphra/ZONOS3-Mini'
$CoreSha = '9d9dfaae33f8b8303f22966e7b047fb976f261b2'
$PatchFiles = @(
    '0002-retake-an-ending-left-unread.patch'
    '0003-textnorm-staticlib-artifact-path.patch'
    '0004-engine-options.patch'
)
# App-local patches, resolved relative to this script and applied after the
# patch-repo ones (their context assumes the tree left behind by 0004).
$LocalPatchFiles = @(
    'zonos3-avx2.patch'
)
$SubmodulePaths = @('servers/ggml/ggml', 'third_party/zyphra-textnorm')

function Invoke-Git {
    # Runs one git command in $Repository and aborts on any failure.
    param(
        [Parameter(Mandatory)] [string]$Repository,
        [Parameter(Mandatory)] [AllowEmptyCollection()] [string[]]$GitArguments,
        [Parameter(Mandatory)] [string]$Description
    )
    $commandLine = "git -C $Repository $($GitArguments -join ' ')"
    Write-Host "> $commandLine"
    & git -c core.autocrlf=false -C $Repository @GitArguments
    if ($LASTEXITCODE -ne 0) {
        throw "git failed ($Description, exit code $LASTEXITCODE): $commandLine"
    }
}

function Test-Git {
    # Runs one git command, discards output; returns $true on exit code 0.
    param(
        [Parameter(Mandatory)] [string]$Repository,
        [Parameter(Mandatory)] [AllowEmptyCollection()] [string[]]$GitArguments
    )
    & git -c core.autocrlf=false -C $Repository @GitArguments 2>$null
    return ($LASTEXITCODE -eq 0)
}

function Get-HeadSha {
    # Returns HEAD of the repository, or $null when no commit is checked out.
    param([Parameter(Mandatory)] [string]$Repository)
    & git -C $Repository rev-parse HEAD 2>$null
}

function Assert-PinnedRepo {
    # Ensures a git repo at $Path holds the pinned commit; initializes it with
    # a shallow fetch-by-SHA when it does not exist yet. Existing directories
    # that are not git repos are never touched - the script throws instead.
    param(
        [Parameter(Mandatory)] [string]$Path,
        [Parameter(Mandatory)] [string]$RemoteUrl,
        [Parameter(Mandatory)] [string]$PinnedSha,
        [Parameter(Mandatory)] [string]$Name
    )
    $pinned = $PinnedSha.ToLowerInvariant()
    if (Test-Path $Path -PathType Container) {
        if (-not (Test-Path (Join-Path $Path '.git'))) {
            throw "$Name already exists at '$Path' but is not a git repository; remove it manually and re-run (this script never deletes files)."
        }
        $head = Get-HeadSha $Path
        if ($head -and ($head.Trim().ToLowerInvariant() -eq $pinned)) {
            Write-Host "$Name already at the pinned commit; skipping fetch"
            return
        }
        Invoke-Git $Path @('fetch', '--quiet', '--depth', '1', 'origin', $PinnedSha) "fetch $Name at $pinned"
    }
    else {
        if (Test-Path $Path) {
            throw "$Name already exists at '$Path' as a non-directory item; remove it manually and re-run."
        }
        New-Item -ItemType Directory -Force -Path $Path | Out-Null
        Invoke-Git $Path @('init', '--quiet') "init $Name"
        Invoke-Git $Path @('config', 'core.autocrlf', 'false') "set core.autocrlf=false in $Name"
        Invoke-Git $Path @('config', 'core.longpaths', 'true') "set core.longpaths=true in $Name"
        Invoke-Git $Path @('remote', 'add', 'origin', $RemoteUrl) "add origin in $Name"
        Invoke-Git $Path @('fetch', '--quiet', '--depth', '1', 'origin', $PinnedSha) "fetch $Name at $pinned"
    }
    $head = Get-HeadSha $Path
    if (-not $head -or ($head.Trim().ToLowerInvariant() -ne $pinned)) {
        Invoke-Git $Path @('checkout', '--quiet', '--detach', 'FETCH_HEAD') "checkout $Name at $pinned"
    }
}

function Test-UpstreamAlreadyPatched {
    # Reproducible whole-tree check for a prepared tree: rebuilds the expected
    # post-patch state in a throwaway index (GIT_INDEX_FILE points at a temp
    # file for the duration and is restored in finally) by staging HEAD via
    # read-tree and applying the patches with --cached, then compares the
    # working tree against that index via git diff --quiet. This is the re-run
    # detector instead of per-patch reverse-checks: once 0004 is in, 0002 no
    # longer reverse-applies because 0004 rewrites the context 0002 created.
    # $true means the tree already carries all patches and never deletes or
    # modifies anything in the repository.
    param(
        [Parameter(Mandatory)] [string]$Repository,
        [Parameter(Mandatory)] [AllowEmptyCollection()] [string[]]$PatchPaths
    )
    $previousIndex = [Environment]::GetEnvironmentVariable('GIT_INDEX_FILE', 'Process')
    $tempIndex = Join-Path ([System.IO.Path]::GetTempPath()) ("zonos3-index-" + [Guid]::NewGuid().ToString('N'))
    try {
        $env:GIT_INDEX_FILE = $tempIndex
        Invoke-Git $Repository @('read-tree', 'HEAD') 'read-tree into the temporary index'
        foreach ($patchPath in $PatchPaths) {
            Invoke-Git $Repository @('apply', '--cached', '--quiet', $patchPath) "stage $(Split-Path -Leaf $patchPath) into the temporary index"
        }
        return (Test-Git $Repository @('diff', '--quiet'))
    }
    finally {
        if ($null -ne $previousIndex) {
            $env:GIT_INDEX_FILE = $previousIndex
        }
        else {
            Remove-Item Env:\GIT_INDEX_FILE -ErrorAction SilentlyContinue
        }
        if (Test-Path $tempIndex) {
            Remove-Item $tempIndex -Force
        }
    }
}

$Destination = [System.IO.Path]::GetFullPath($Destination)
$patchDir = Join-Path $Destination 'zonos3-rs'
# -avx2 suffix: moves with the patch set below, so a patch-set change never
# reuses an old tree (see the header comment).
$coreDir = Join-Path $Destination 'ZONOS3-Mini-avx2'
Write-Host "Preparing the pinned ZONOS3 upstream in '$Destination'"

Assert-PinnedRepo -Path $patchDir -RemoteUrl $PatchRepoUrl -PinnedSha $PatchRepoSha -Name 'zonos3-rs (patches)'
Assert-PinnedRepo -Path $coreDir -RemoteUrl $CoreRepoUrl -PinnedSha $CoreSha -Name 'ZONOS3-Mini (core)'

# Submodules of the pinned core (guide: servers/ggml/ggml and third_party/zyphra-textnorm).
$submoduleArgs = @('submodule', 'update', '--init', '--quiet', '--depth', '1') + $SubmodulePaths
Invoke-Git $coreDir $submoduleArgs 'init ZONOS3-Mini submodules'

# Resolve the patch files up front; the whole-tree check needs them too.
# $patchNames stays index-aligned with $patchPaths so the apply loop and the
# messages can use the patch name regardless of where a patch comes from.
$patchPaths = @()
$patchNames = @()
foreach ($patchName in $PatchFiles) {
    $patchPath = Join-Path $patchDir (Join-Path 'patches' $patchName)
    if (-not (Test-Path $patchPath -PathType Leaf)) {
        throw "patch file not found after checkout: $patchPath"
    }
    $patchPaths += $patchPath
    $patchNames += $patchName
}
foreach ($patchName in $LocalPatchFiles) {
    $patchPath = Join-Path $PSScriptRoot $patchName
    if (-not (Test-Path $patchPath -PathType Leaf)) {
        throw "local patch file not found: $patchPath"
    }
    $patchPaths += $patchPath
    $patchNames += $patchName
}

# Apply the patches exactly as the guide does. A tree that already carries
# them (re-run) passes the whole-tree check and skips the cycle; anything
# else falls through to plain sequential application.
if (Test-UpstreamAlreadyPatched -Repository $coreDir -PatchPaths $patchPaths) {
    Write-Host "patches $($patchNames -join ', ') are already fully applied (working tree matches the expected index); skipping the patch cycle"
}
else {
    for ($i = 0; $i -lt $patchNames.Count; $i++) {
        $patchName = $patchNames[$i]
        $patchPath = $patchPaths[$i]
        if (Test-Git $coreDir @('apply', '--check', '--reverse', $patchPath)) {
            Write-Host "patch $patchName is already applied; skipping"
            continue
        }
        if (-not (Test-Git $coreDir @('apply', '--check', $patchPath))) {
            throw "patch $patchName neither applies cleanly nor is already applied; the tree at '$coreDir' was modified outside this script - clean it up manually and re-run."
        }
        Invoke-Git $coreDir @('apply', $patchPath) "apply $patchName"
        Write-Host "applied $patchName"
    }
}

# Sanity-check the tree the way crates/zonos3-sys/build.rs does.
$upstream = Join-Path $coreDir 'servers\ggml'
$requiredFiles = @(
    (Join-Path $upstream 'ggml\include\ggml.h'),
    (Join-Path $upstream '..\..\third_party\zyphra-textnorm\Cargo.toml')
)
foreach ($requiredFile in $requiredFiles) {
    if (-not (Test-Path $requiredFile -PathType Leaf)) {
        throw "prepared upstream is incomplete: '$requiredFile' is missing"
    }
}

$env:ZONOS3_UPSTREAM = $upstream
Write-Host "ZONOS3_UPSTREAM=$upstream"
if ($env:GITHUB_ENV) {
    Add-Content -Path $env:GITHUB_ENV -Value "ZONOS3_UPSTREAM=$upstream"
}
