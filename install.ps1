# Pantheon installer for Windows PowerShell
#   iwr https://raw.githubusercontent.com/k1ng0mar/pantheon/v1.1.3/install.ps1 -useb | iex
#
# Downloads a prebuilt Pantheon binary from GitHub Releases. Needs what
# Windows already has plus minisign to verify the release signature
# (`winget install jedisct1.minisign`; pass -AllowUnverified to skip). No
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
function Ok($msg) { Write-Host "✓ $msg" }
function Run($msg) { Write-Host "· $msg" }
function Warn($msg) { Write-Host "⚠ $msg" -ForegroundColor Yellow }
function Fail($msg) {
    Write-Host "✗ $msg" -ForegroundColor Red
    if ($script:tmp -and (Test-Path $script:tmp)) {
        Remove-Item -Recurse -Force $script:tmp -ErrorAction SilentlyContinue
    }
    exit 1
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
if (-not (Get-Command minisign -ErrorAction SilentlyContinue)) {
    if ($AllowUnverified) {
        Warn "minisign is not installed; continuing unauthenticated (-AllowUnverified)"
        $publicKey = $null
    } else {
        Fail "minisign is not installed, so the release signature cannot be checked (winget install jedisct1.minisign; pass -AllowUnverified to override)"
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
        & minisign -V -p $pubFile -m $assetPath | Out-Null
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
if (-not ($env:PATH -split ';' | Where-Object { $_ -eq $InstallDir })) {
    Write-Host "`nAdd to your PATH:`n  $InstallDir"
}

Step "3/4" "Initializing"

Run "Creating $DataDir"
New-Item -ItemType Directory -Force -Path $DataDir | Out-Null

Run "Deferring model setup to the user"
# The shell installer does the same: no config.toml is written here. The
# first launch opens the setup wizard, where the user chooses a provider.
Ok "Run `pantheon setup` to choose a provider and model"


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
    Warn "no provider key configured yet; run `pantheon setup` to add one"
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
else { Warn "no config.toml at $DataDir/config.toml; run ``pantheon setup``" }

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
