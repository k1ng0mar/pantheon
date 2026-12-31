# Pantheon installer for Windows PowerShell
#   iwr https://raw.githubusercontent.com/k1ng0mar/pantheon/v1.1.3/install.ps1 -useb | iex
#
# Downloads a prebuilt Pantheon binary from GitHub Releases and verifies its
# minisign signature against the release key pinned below. When minisign is
# not installed, a portable build pinned by version and SHA-256 in this
# script is downloaded and used instead, so verification stays fail-closed
# with nothing extra to install (pass -AllowUnverified to opt out). No
# Node, npm, Git, Python, Rust, or Cargo required.
param(
    [string]$Version = "latest",
    [string]$Repo = "k1ng0mar/pantheon",
    [string]$InstallDir = "$HOME/.local/bin",
    [string]$DataDir = "$HOME/.pantheon",
    [int]$ProbeTimeoutSecs = 10,
    [switch]$AllowUnverified
)

$ErrorActionPreference = "Stop"

function Step($n, $title) { Write-Host "`n[$n] $title`n" }
function Ok($msg) { Write-Host "[OK] $msg" }
function Run($msg) { Write-Host "-> $msg" }
function Warn($msg) { Write-Host "[!] $msg" -ForegroundColor Yellow }
function Fail($msg) {
    Write-Host "[X] $msg" -ForegroundColor Red
    if ($script:tmp -and (Test-Path $script:tmp)) {
        Remove-Item -Recurse -Force $script:tmp -ErrorAction SilentlyContinue
    }
    exit 1
}

# Is $dir already in a semicolon-separated PATH list? Comparison ignores
# case, slash direction and trailing slashes, because Windows paths arrive
# in all three forms and a duplicate PATH entry is the bug this avoids.
function Test-PathListContains([string]$list, [string]$dir) {
    if ([string]::IsNullOrEmpty($list)) { return $false }
    foreach ($entry in $list -split ';') {
        if ($entry.TrimEnd('/','\').Replace('/','\') -eq $dir) { return $true }
    }
    return $false
}

# Portable minisign, pinned by version and SHA-256 so the verification tool
# itself cannot be swapped by a malicious mirror: a bad archive fails the
# hash check before anything is executed. Bump the version, URL and hash
# together (the same rotation drill as the release public key). The env
# overrides exist for that rotation drill and for tests.
function Install-PortableMinisign {
    $version = "2.0.1"
    $url = "https://github.com/jedisct1/minisign/releases/download/$version/minisign-$version-win64.zip"
    $expected = "c96dba875b7b8ad9c0e5f1341182ee1854f03f8b0315dfd7faa39a9770297bf9"
    if ($env:PANTHEON_MINISIGN_PORTABLE_URL) { $url = $env:PANTHEON_MINISIGN_PORTABLE_URL }
    if ($env:PANTHEON_MINISIGN_PORTABLE_SHA256) { $expected = $env:PANTHEON_MINISIGN_PORTABLE_SHA256 }

    $archive = Join-Path $script:tmp "minisign-portable.zip"
    Invoke-WebRequest $url -OutFile $archive -UseBasicParsing
    $actual = (Get-FileHash $archive -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected.ToLowerInvariant()) {
        throw "portable minisign checksum mismatch (expected $expected, got $actual); refusing to run an unverified verification tool"
    }
    $dest = Join-Path $script:tmp "minisign-portable"
    Expand-Archive -Path $archive -DestinationPath $dest -Force
    # This installer refuses ARM64 above, so x86_64 is the only Windows
    # architecture that can reach this point.
    $exe = Get-ChildItem -Path $dest -Recurse -Filter "minisign.exe" |
        Where-Object { $_.FullName -match "x86_64" } |
        Select-Object -First 1
    if (-not $exe) { throw "portable minisign archive held no x86_64 minisign.exe" }
    return $exe.FullName
}

Write-Host "Preparing Pantheon installer...`n"
Write-Host "  PANTHEON"
Write-Host "  Agent runtime for autonomous work.`n"

$script:tmp = $null
$arch = $env:PROCESSOR_ARCHITECTURE
if ($arch -eq "x86" -and $env:PROCESSOR_ARCHITEW6432) { $arch = $env:PROCESSOR_ARCHITEW6432 }
if ($arch -eq "AMD64") { $archId = "x86_64" }
elseif ($arch -eq "ARM64") { Fail "unsupported architecture: ARM64 (there is no Windows arm64 CLI build yet)" }
else { Fail "unsupported architecture: $arch (Pantheon ships an x86_64 Windows binary)" }

Ok "Detected: windows"
Ok "Architecture: $archId"
Write-Host "`nInstall plan"
Write-Host "OS: windows"
Write-Host "Architecture: $archId"
Write-Host "Install method: GitHub release"
Write-Host "Requested version: $Version"
Write-Host "Install directory: $InstallDir"
Write-Host "Binary: $InstallDir/pantheon.exe"

Step "1/4" "Checking environment"
Ok "windows detected"
Ok "$archId detected"
# Check the cmdlets the installer actually relies on before claiming the
# environment is ready: old PowerShell versions lack some of these, and
# failing here names the gap instead of surfacing it mid-download.
$missingCmdlets = @("Invoke-WebRequest", "Expand-Archive", "Get-FileHash") |
    Where-Object { -not (Get-Command $_ -ErrorAction SilentlyContinue) }
if ($missingCmdlets) {
    Fail "this PowerShell is missing required cmdlets: $($missingCmdlets -join ', ') (use PowerShell 5.1 or newer)"
}
Ok "Required runtime dependencies found"

Step "2/4" "Installing Pantheon"

Run "Resolving $Version release"
$tag = $Version
if ($Version -eq "latest") {
    # Learn the tag from the /releases/latest redirect, the same way
    # install.sh does with curl's %{url_effective}: follow the redirect and
    # read the final URL. The old code refused the redirect and looked for
    # the Location header only inside a catch block, but GetResponse does
    # not throw for a 302, so the header was always discarded and "latest"
    # installs could never resolve.
    $resolveError = $null
    try {
        $req = [System.Net.WebRequest]::Create("https://github.com/$Repo/releases/latest")
        $req.AllowAutoRedirect = $true
        $req.UserAgent = "pantheon-installer"
        $resp = $req.GetResponse()
        try {
            $finalUrl = $resp.ResponseUri.AbsoluteUri
            $loc = $resp.Headers["Location"]
        } finally {
            $resp.Close()
        }
        foreach ($candidate in @($finalUrl, $loc)) {
            if ($candidate -and $candidate -match "/tag/([^?#]+)") {
                $tag = $Matches[1].TrimEnd("/")
                break
            }
        }
    } catch {
        # Some .NET versions surface a redirect as a WebException rather than
        # returning it; its response still carries the Location header.
        # Method-call failures wrap that WebException one level deep, so
        # unwrap to report the real reason and to find the response.
        $ex = $_.Exception
        if ($ex.InnerException) { $ex = $ex.InnerException }
        $resolveError = $ex.Message
        $response = $ex.Response
        if ($response) {
            $loc = $response.Headers["Location"]
            if ($loc -and $loc -match "/tag/([^?#]+)") { $tag = $Matches[1].TrimEnd("/") }
        }
    }
    if ($tag -eq "latest") {
        $reason = if ($resolveError) { ": $resolveError" } else { "" }
        Fail "could not resolve the latest release for $Repo$reason`nCheck your network, or pass -Version <tag> to pick a release from https://github.com/$Repo/releases"
    }
}

$asset = "pantheon-$tag-windows-$archId.zip"
$url = "https://github.com/$Repo/releases/download/$tag/$asset"

Run "Downloading Pantheon $tag"
$script:tmp = Join-Path $env:TEMP ("pantheon-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $script:tmp | Out-Null
try {
    Invoke-WebRequest $url -OutFile (Join-Path $script:tmp $asset) -UseBasicParsing
} catch {
    Fail "download failed: $url (check the version and your network)"
}

Run "Verifying release"
$assetPath = Join-Path $script:tmp $asset
$verified = $false
try {
    Invoke-WebRequest "$url.sha256" -OutFile (Join-Path $script:tmp "$asset.sha256") -UseBasicParsing
    $expected = ((Get-Content (Join-Path $script:tmp "$asset.sha256") -Raw) -split '\s+')[0]
    $actual = (Get-FileHash $assetPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected.ToLowerInvariant()) { throw "checksum mismatch for $asset" }
    $verified = $true
    Ok "Checksum verified (integrity only; the checksum comes from the same origin)"
} catch {
    if ($AllowUnverified) {
        Warn "could not verify checksum: $($_.Exception.Message); continuing unauthenticated (-AllowUnverified)"
    } else {
        Fail "could not verify checksum: $($_.Exception.Message) (pass -AllowUnverified to override)"
    }
}

# The checksum proves integrity, not authorship. Authorship comes from the
# minisign signature, checked against the release key embedded here (the
# same key `pantheon update` pins; see docs/release-signing.md).
# PANTHEON_MINISIGN_PUBKEY overrides it for key rotation or testing.
$publicKey = $env:PANTHEON_MINISIGN_PUBKEY
if ([string]::IsNullOrWhiteSpace($publicKey)) {
    $publicKey = "RWQfdih4Dd0BpT+16PEvcBm9h0F1LOmTY/mHksosHvt/sl0JUbIlXlpO"
}
# Prefer a system minisign; otherwise fetch the pinned portable build, so a
# machine with nothing installed still gets signature verification instead
# of a demand to install tooling first.
$minisignExe = $null
$minisignCmd = Get-Command minisign -ErrorAction SilentlyContinue
if ($minisignCmd) { $minisignExe = $minisignCmd.Source }
if (-not $minisignExe -and -not [string]::IsNullOrWhiteSpace($publicKey)) {
    Run "minisign not found; fetching the pinned portable build"
    try {
        $minisignExe = Install-PortableMinisign
        Ok "Portable minisign ready (pinned SHA-256 verified)"
    } catch {
        if ($AllowUnverified) {
            Warn "portable minisign unavailable: $($_.Exception.Message); continuing unauthenticated (-AllowUnverified)"
            $publicKey = $null
        } else {
            Fail "minisign is not installed and the pinned portable build failed: $($_.Exception.Message) (pass -AllowUnverified to override)"
        }
    }
}
if (-not [string]::IsNullOrWhiteSpace($publicKey)) {
    $keyLine = $publicKey -split "`n" | Where-Object { $_ -match '^RW' } | Select-Object -First 1
    if (-not $keyLine) { Fail "PANTHEON_MINISIGN_PUBKEY holds no 'RW...' key line" }
    $pubFile = Join-Path $script:tmp "minisign.pub"
    "untrusted comment: pantheon release key`n$($keyLine.Trim())`n" | Out-File -FilePath $pubFile -Encoding ascii
    try {
        Invoke-WebRequest "$url.minisig" -OutFile (Join-Path $script:tmp "$asset.minisig") -UseBasicParsing
    } catch {
        if ($AllowUnverified) { Warn "no .minisig published for $asset; continuing unauthenticated" }
        else { Fail "no signature published for $asset (pass -AllowUnverified to override)" }
    }
    if (Test-Path (Join-Path $script:tmp "$asset.minisig")) {
        & $minisignExe -V -p $pubFile -m $assetPath | Out-Null
        if ($LASTEXITCODE -ne 0) { Fail "signature verification FAILED for $asset" }
        Ok "Signature verified against the pinned key"
    }
} elseif (-not $AllowUnverified) {
    Fail "no authenticated release verification was possible"
}

Run "Installing binaries"
Expand-Archive -Path (Join-Path $script:tmp $asset) -DestinationPath $script:tmp -Force
$bin = Get-ChildItem -Path $script:tmp -Recurse -Filter "pantheon.exe" | Select-Object -First 1
if (-not $bin) { Fail "archive did not contain a pantheon.exe binary" }
$helper = Get-ChildItem -Path $script:tmp -Recurse -Filter "pantheon-helper.exe" | Select-Object -First 1
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Copy-Item $bin.FullName "$InstallDir/pantheon.exe" -Force
if ($helper) { Copy-Item $helper.FullName "$InstallDir/pantheon-helper.exe" -Force }

Ok "Pantheon installed"
Ok "Binary installed at $InstallDir/pantheon.exe"
if ($helper) { Ok "Update helper installed at $InstallDir/pantheon-helper.exe" }
else { Warn "archive did not contain pantheon-helper.exe; self-update will bootstrap it on first use" }
# PATH: the shell installer appends to the user's rc file; the Windows
# equivalent is the persistent per-user PATH, which needs no admin rights.
# Add the install directory once, and to this process too so the current
# terminal benefits immediately. This is a convenience, not a requirement
# for the install, so a failure warns instead of aborting.
$pathDir = $InstallDir.TrimEnd('/','\').Replace('/','\')
$userPathRaw = [Environment]::GetEnvironmentVariable("Path", "User")
$procHas = Test-PathListContains $env:PATH $pathDir
$userHas = Test-PathListContains $userPathRaw $pathDir
if (-not $procHas) {
    # Current process first: true even when the persistent PATH already had
    # the entry but this terminal was opened before it was written.
    $env:PATH = if ([string]::IsNullOrEmpty($env:PATH)) { $pathDir } else { "$env:PATH;$pathDir" }
}
if ($userHas) {
    Ok "PATH already includes $pathDir"
} else {
    try {
        $newUserPath = if ([string]::IsNullOrEmpty($userPathRaw)) { $pathDir } else { "$userPathRaw;$pathDir" }
        [Environment]::SetEnvironmentVariable("Path", $newUserPath, "User")
        # Best-effort: tell running applications the environment changed so
        # new terminals inherit the new PATH without a sign-out. The
        # persistent value is already written, so failure here is harmless.
        try {
            Add-Type -Namespace PantheonInstaller -Name NativeMethods -MemberDefinition @'
[DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Auto)]
public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint Msg, IntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out IntPtr lpdwResult);
'@
            $broadcastResult = [IntPtr]::Zero
            [PantheonInstaller.NativeMethods]::SendMessageTimeout([IntPtr]0xFFFF, 0x001A, [IntPtr]0, "Environment", 2, 5000, [ref]$broadcastResult) | Out-Null
        } catch {
            # New terminals may need a sign-out to see the new PATH.
        }
        Ok "Added $pathDir to your user PATH - new terminals can run ``pantheon``"
    } catch {
        Warn "could not update PATH automatically: $($_.Exception.Message); add it manually: $pathDir"
    }
}

Step "3/4" "Initializing"

Run "Creating $DataDir"
New-Item -ItemType Directory -Force -Path $DataDir | Out-Null

Run "Deferring model setup to the user"
# The shell installer does the same: no config.toml is written here. The
# first launch opens the setup wizard, where the user chooses a provider.
Ok "Run ``pantheon`` to start; the first launch opens setup"


Run "Initializing local storage"
New-Item -ItemType Directory -Force -Path (Join-Path $DataDir "skills") | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $DataDir "gateway") | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $DataDir "extensions") | Out-Null
Ok "Local storage ready"

Run "Checking provider configuration"
$configFile = Join-Path $DataDir "config.toml"
if ((Test-Path $configFile) -and (Select-String -Path $configFile -Pattern "api_key_env" -Quiet)) {
    Ok "Provider key configured (env var named in config.toml)"
} else {
    Warn "no provider key configured yet; ``pantheon`` opens setup on first launch"
}

Ok "Pantheon initialized"

Step "4/4" "Verifying installation"

& "$InstallDir/pantheon.exe" --version | Out-Null
if ($LASTEXITCODE -ne 0) {
    Fail "pantheon --version failed; the binary at $InstallDir/pantheon.exe does not run"
}
Ok "pantheon --version"

# Runtime probe: bounded via a job so a hang reports as a timeout,
# never as a failed install.
Run "Runtime check"
$job = Start-Job -ScriptBlock {
    param($b)
    & $b doctor *> $null
    [pscustomobject]@{ ExitCode = $LASTEXITCODE }
} -ArgumentList "$InstallDir/pantheon.exe"
$done = Wait-Job $job -Timeout $ProbeTimeoutSecs
if ($done) {
    $probeResult = Receive-Job $job -ErrorAction SilentlyContinue
    Remove-Job $job -Force
    # doctor exits non-zero when a provider key is missing: the normal
    # fresh-install state, a warning rather than a failure.
    if ($probeResult -and $probeResult.ExitCode -eq 0) { Ok "Runtime check" }
    else { Warn "Runtime check reported issues; run `pantheon doctor` for details" }
} else {
    Remove-Job $job -Force
    Warn "Runtime probe timed out after ${ProbeTimeoutSecs}s"
    Ok "Installation completed successfully"
    Write-Host "`nPantheon is installed, but the runtime check could not complete."
    Write-Host "Run ``pantheon doctor`` to diagnose."
}

if (Test-Path (Join-Path $DataDir "config.toml")) { Ok "Configuration check" }
else { Warn "no config.toml yet; ``pantheon`` opens setup on first launch" }

try {
    $probe = Join-Path $DataDir ".pantheon-write-test"
    [System.IO.File]::WriteAllText($probe, "ok")
    Remove-Item $probe -Force
    Ok "Storage check"
} catch {
    Warn "Storage check: $DataDir is not writable"
}

$installed = (& "$InstallDir/pantheon.exe" --version) -replace '.*\s', ''
if (-not $installed) { $installed = $tag }

Write-Host "`nPantheon is ready.`n"
Write-Host "  pantheon          Start Pantheon"
Write-Host "  pantheon doctor   Diagnose your installation"
Write-Host "  pantheon update   Update Pantheon"
Write-Host "  pantheon --help   Show available commands`n"
Write-Host "  Config:`n    $DataDir/config.toml`n"
Write-Host "  Docs:`n    https://github.com/$Repo`n"
Write-Host "  Version:`n    $installed"

Remove-Item -Recurse -Force $script:tmp -ErrorAction SilentlyContinue

# Handoff: a fresh install opens the setup wizard on first launch, so
# starting Pantheon here takes the operator straight into setup without a
# second command. Interactive consoles only; a non-interactive install
# keeps the banner above as its whole handoff.
if ([Environment]::UserInteractive) {
    try {
        $answer = Read-Host "`nPress Enter to start Pantheon now (first launch opens setup), or type n to finish"
        if ($answer -ne "n" -and $answer -ne "no") {
            & "$InstallDir/pantheon.exe"
        }
    } catch {
        # No console to read from: the banner above is enough.
    }
}
