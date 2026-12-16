<#
.SYNOPSIS
    Nuntio Installer for Windows (PowerShell 5.1+ & PowerShell 7+).

.DESCRIPTION
    Supports interactive or flag-driven installation of:
      1) Standalone app only (`nuntio.exe` TUI & CLI binary + optional User PATH)
      2) Neovim / LazyVim plugin setup only (`%LOCALAPPDATA%\nvim\lua\plugins\nuntio.lua`)
      3) Both (binary + LazyVim setup wired with `transport = "native"`)

.EXAMPLE
    irm https://raw.githubusercontent.com/ericklima-ca/nuntio.nvim/main/install.ps1 | iex

.EXAMPLE
    & ([scriptblock]::Create((irm https://raw.githubusercontent.com/ericklima-ca/nuntio.nvim/main/install.ps1))) -Mode both
#>
[CmdletBinding()]
param(
    [ValidateSet("", "standalone", "lazyvim", "both")]
    [string]$Mode = $(if ($env:NUNTIO_MODE) { $env:NUNTIO_MODE } else { "" }),

    [string]$Version = $env:NUNTIO_VERSION,

    [string]$InstallDir = "",

    [string]$NvimConfig = "",

    [switch]$Force,

    [switch]$Yes,

    [switch]$SkipPath
)

$ErrorActionPreference = "Stop"

# Ensure TLS 1.2 on Windows PowerShell 5.1
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {
    # Ignore on newer .NET runtimes that manage TLS automatically
}

$Repo = "ericklima-ca/nuntio.nvim"
$Target = "x86_64-pc-windows-msvc"

if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    if (-not [string]::IsNullOrWhiteSpace($env:NUNTIO_INSTALL_DIR)) {
        $InstallDir = $env:NUNTIO_INSTALL_DIR
    } else {
        $InstallDir = Join-Path $env:LOCALAPPDATA "Programs\nuntio"
    }
}

if ([string]::IsNullOrWhiteSpace($NvimConfig)) {
    if (-not [string]::IsNullOrWhiteSpace($env:NUNTIO_NVIM_CONFIG)) {
        $NvimConfig = $env:NUNTIO_NVIM_CONFIG
    } else {
        $appName = if ([string]::IsNullOrWhiteSpace($env:NVIM_APPNAME)) { "nvim" } else { $env:NVIM_APPNAME }
        $NvimConfig = Join-Path $env:LOCALAPPDATA $appName
    }
}

function Write-Info([string]$Message) {
    Write-Host "==> " -ForegroundColor Cyan -NoNewline
    Write-Host $Message -ForegroundColor White
}

function Write-Ok([string]$Message) {
    Write-Host "  [ok] " -ForegroundColor Green -NoNewline
    Write-Host $Message
}

function Write-WarnMsg([string]$Message) {
    Write-Host "  [!] " -ForegroundColor Yellow -NoNewline
    Write-Host $Message
}

function Select-InstallMode {
    if (-not [string]::IsNullOrWhiteSpace($script:Mode)) {
        return
    }

    Write-Host ""
    Write-Host "  NUNTIO " -ForegroundColor Cyan -NoNewline
    Write-Host "beta" -ForegroundColor Yellow -NoNewline
    Write-Host "  - Local-first API Workbench & Neovim Plugin" -ForegroundColor DarkGray
    Write-Host ""
    Write-Host "  Choose what to install:"
    Write-Host "    1) Standalone app only       (nuntio.exe TUI & CLI binary)"
    Write-Host "    2) Neovim / LazyVim only     (lua\plugins\nuntio.lua)"
    Write-Host "    3) Both (Recommended)        (nuntio.exe + LazyVim with native transport)"
    Write-Host ""

    $choice = Read-Host "  Select [1-3] (default 3)"
    if ([string]::IsNullOrWhiteSpace($choice)) {
        $choice = "3"
    }
    switch ($choice.Trim()) {
        "1" { $script:Mode = "standalone" }
        "2" { $script:Mode = "lazyvim" }
        "3" { $script:Mode = "both" }
        default { throw "Invalid selection '$choice'. Expected 1, 2, or 3." }
    }
    Write-Host ""
}

function Add-ToUserPath([string]$Dir) {
    $currentUserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $entries = @()
    if (-not [string]::IsNullOrWhiteSpace($currentUserPath)) {
        $entries = $currentUserPath.Split(";") | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    }

    $normalizedDir = $Dir.TrimEnd("\")
    $alreadyPresent = $false
    foreach ($entry in $entries) {
        if ($entry.TrimEnd("\").Equals($normalizedDir, [System.StringComparison]::OrdinalIgnoreCase)) {
            $alreadyPresent = $true
            break
        }
    }

    if ($alreadyPresent) {
        Write-Ok "$Dir is already on your User PATH"
    } else {
        $newPath = if ($entries.Count -gt 0) { ($entries -join ";") + ";" + $Dir } else { $Dir }
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        Write-Ok "Added $Dir to your User PATH (restart terminal to pick it up globally)"
    }

    # Also update current session PATH so `nuntio` works immediately in this window
    $sessionEntries = $env:Path.Split(";") | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    $inSession = $false
    foreach ($entry in $sessionEntries) {
        if ($entry.TrimEnd("\").Equals($normalizedDir, [System.StringComparison]::OrdinalIgnoreCase)) {
            $inSession = $true
            break
        }
    }
    if (-not $inSession) {
        $env:Path = "$Dir;$env:Path"
    }
}

function Install-NuntioBinary {
    Write-Info "Installing standalone Nuntio binary ($Target)..."

    $headers = @{
        "Accept"     = "application/vnd.github+json"
        "User-Agent" = "nuntio-installer"
    }

    $tag = $script:Version
    $assetName = ""
    $assetUrl = ""

    if (-not [string]::IsNullOrWhiteSpace($tag)) {
        $assetName = "nuntio-$tag-$Target.zip"
        $assetUrl = "https://github.com/$Repo/releases/download/$tag/$assetName"
    } else {
        $releases = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases?per_page=20" -Headers $headers
        foreach ($rel in $releases) {
            foreach ($asset in $rel.assets) {
                if ($asset.name -like "nuntio-*-$Target.zip") {
                    $tag = $rel.tag_name
                    $assetName = $asset.name
                    $assetUrl = $asset.browser_download_url
                    break
                }
            }
            if (-not [string]::IsNullOrWhiteSpace($assetUrl)) {
                break
            }
        }
        if ([string]::IsNullOrWhiteSpace($assetUrl)) {
            throw "No prebuilt Windows binary found on $Repo. Build from source with: `$env:AWS_LC_SYS_PREBUILT_NASM='1'; cargo install --git https://github.com/$Repo --locked nuntio"
        }
    }

    $sumsUrl = "https://github.com/$Repo/releases/download/$tag/SHA256SUMS.txt"
    Write-Ok "Selected release: $tag"

    $tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("nuntio-install-" + [System.Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $tempDir | Out-Null

    try {
        $zipPath = Join-Path $tempDir $assetName
        $sumsPath = Join-Path $tempDir "SHA256SUMS.txt"

        Write-Info "Downloading $assetName..."
        $prevProgress = $ProgressPreference
        $ProgressPreference = "SilentlyContinue"
        try {
            Invoke-WebRequest -Uri $assetUrl -OutFile $zipPath -UseBasicParsing
            Invoke-WebRequest -Uri $sumsUrl -OutFile $sumsPath -UseBasicParsing
        } finally {
            $ProgressPreference = $prevProgress
        }

        # Verify SHA-256 checksum
        $expectedHash = ""
        foreach ($line in (Get-Content -Path $sumsPath)) {
            $trimmed = $line.Trim()
            if ([string]::IsNullOrWhiteSpace($trimmed)) { continue }
            $parts = $trimmed -split "\s+"
            if ($parts.Length -ge 2 -and $parts[1] -eq $assetName) {
                $expectedHash = $parts[0].ToLowerInvariant()
                break
            }
        }
        if ([string]::IsNullOrWhiteSpace($expectedHash)) {
            throw "Checksum for '$assetName' not found in SHA256SUMS.txt"
        }

        $actualHash = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualHash -ne $expectedHash) {
            throw "SHA-256 verification failed for $assetName (expected $expectedHash, got $actualHash)"
        }
        Write-Ok ("SHA-256 verified ({0}...)" -f $expectedHash.Substring(0, 12))

        $extractDir = Join-Path $tempDir "extracted"
        Expand-Archive -Path $zipPath -DestinationPath $extractDir -Force

        $exeFile = Get-ChildItem -Path $extractDir -Recurse -Filter "nuntio.exe" | Select-Object -First 1
        if ($null -eq $exeFile) {
            throw "Archive did not contain nuntio.exe"
        }

        New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
        $destExe = Join-Path $InstallDir "nuntio.exe"
        Copy-Item -Path $exeFile.FullName -Destination $destExe -Force
        Write-Ok "Installed binary to $destExe"

        $verOut = (& $destExe --version) -join " "
        if ($LASTEXITCODE -eq 0 -and -not [string]::IsNullOrWhiteSpace($verOut)) {
            Write-Ok "Verified: $verOut"
        }

        if (-not $SkipPath) {
            Add-ToUserPath -Dir $InstallDir
        } else {
            Write-WarnMsg "Skipped modifying User PATH (-SkipPath). Run via: $destExe tui"
        }
    } finally {
        if (Test-Path $tempDir) {
            Remove-Item -Recurse -Force $tempDir -ErrorAction SilentlyContinue
        }
    }
}

function Get-LazyVimSpec([bool]$UseNative) {
    if ($UseNative) {
        if ($SkipPath) {
            $luaPath = (Join-Path $InstallDir "nuntio.exe").Replace("\", "/")
            $optsBlock = "  opts = {`n    transport = `"native`",`n    native_path = `"$luaPath`",`n  },"
        } else {
            $optsBlock = "  opts = {`n    transport = `"native`",`n  },"
        }
    } else {
        $optsBlock = "  opts = {},"
    }

    return @"
return {
  "ericklima-ca/nuntio.nvim",
  ft = { "http", "rest" },
  cmd = { "Nuntio", "NuntioFormat" },
$optsBlock
  keys = {
    { "<leader>rr", "<cmd>Nuntio run<cr>", desc = "Run HTTP Request", mode = { "n", "v" } },
    { "<leader>ra", "<cmd>Nuntio run_all<cr>", desc = "Run All HTTP Requests" },
    { "<leader>rp", "<cmd>Nuntio replay<cr>", desc = "Replay HTTP Request" },
    { "<leader>rt", "<cmd>Nuntio toggle<cr>", desc = "Toggle HTTP Response" },
    { "<leader>rv", "<cmd>Nuntio response<cr>", desc = "View Request Response" },
    { "<leader>rl", "<cmd>Nuntio last<cr>", desc = "View Latest Response" },
    { "<leader>rw", "<cmd>Nuntio focus<cr>", desc = "Focus HTTP Response" },
    { "<leader>rh", "<cmd>Nuntio history<cr>", desc = "HTTP Response History" },
    { "<leader>rd", "<cmd>Nuntio diff<cr>", desc = "Diff HTTP Responses" },
    { "<leader>rq", "<cmd>Nuntio close<cr>", desc = "Close HTTP Response" },
    { "<leader>rf", "<cmd>Nuntio find<cr>", desc = "Find HTTP Request" },
    { "<leader>re", "<cmd>Nuntio env<cr>", desc = "Select HTTP Environment" },
    { "<leader>ri", "<cmd>Nuntio inspect<cr>", desc = "Inspect HTTP Request" },
    { "<leader>rc", "<cmd>Nuntio curl<cr>", desc = "Copy Request as cURL" },
    { "<leader>rC", "<cmd>Nuntio from_curl<cr>", desc = "Paste Request from cURL" },
    { "<leader>rF", "<cmd>Nuntio format<cr>", desc = "Format HTTP Document" },
    { "<leader>rj", "<cmd>Nuntio cookies<cr>", desc = "Manage Cookie Jar" },
    { "<leader>rs", "<cmd>Nuntio scratchpad<cr>", desc = "Open HTTP Scratchpad" },
    { "]r", "<cmd>Nuntio next<cr>", desc = "Next HTTP Request", ft = { "http", "rest" } },
    { "[r", "<cmd>Nuntio prev<cr>", desc = "Previous HTTP Request", ft = { "http", "rest" } },
  },
}
"@
}

function Install-LazyVimConfig([bool]$UseNative) {
    $pluginsDir = Join-Path $NvimConfig "lua\plugins"
    $targetFile = Join-Path $pluginsDir "nuntio.lua"

    Write-Info "Configuring Neovim / LazyVim plugin spec..."

    if (-not (Test-Path $pluginsDir)) {
        if ($Force -or $Yes) {
            New-Item -ItemType Directory -Force -Path $pluginsDir | Out-Null
        } else {
            Write-WarnMsg "LazyVim plugins directory not found at $pluginsDir"
            $ans = Read-Host "  Create $pluginsDir and write nuntio.lua? [Y/n]"
            if ([string]::IsNullOrWhiteSpace($ans) -or $ans.Trim() -match "^[yY]") {
                New-Item -ItemType Directory -Force -Path $pluginsDir | Out-Null
            } else {
                Write-WarnMsg "Skipped writing file. Copy this spec into your lazy.nvim config:"
                Write-Host ""
                Write-Host (Get-LazyVimSpec -UseNative $UseNative)
                Write-Host ""
                return
            }
        }
    }

    if ((Test-Path $targetFile) -and (-not $Force)) {
        if ($Yes) {
            Write-WarnMsg "Existing $targetFile left untouched (pass -Force to overwrite)."
            return
        }
        Write-WarnMsg "Existing plugin config found at $targetFile"
        $ans = Read-Host "  Overwrite $targetFile? [y/N]"
        if (-not ($ans.Trim() -match "^[yY]")) {
            Write-WarnMsg "Kept existing $targetFile untouched."
            return
        }
    }

    $spec = Get-LazyVimSpec -UseNative $UseNative
    [System.IO.File]::WriteAllText($targetFile, ($spec -replace "`r`n", "`n") + "`n", (New-Object System.Text.UTF8Encoding($false)))
    Write-Ok "Wrote LazyVim plugin spec to $targetFile"
    if ($UseNative) {
        Write-Ok "Enabled native Rust transport (HTTP/2, SSE, unary & streaming gRPC)"
    } else {
        Write-Ok "Configured default curl transport (no standalone binary required)"
    }
}

Select-InstallMode

switch ($Mode) {
    "standalone" {
        Install-NuntioBinary
    }
    "lazyvim" {
        Install-LazyVimConfig -UseNative $false
    }
    "both" {
        Install-NuntioBinary
        Write-Host ""
        Install-LazyVimConfig -UseNative $true
    }
}

Write-Host ""
Write-Host "Done!" -ForegroundColor Green
if ($Mode -eq "standalone" -or $Mode -eq "both") {
    Write-Host "  - Launch the standalone TUI:  nuntio tui"
}
if ($Mode -eq "lazyvim" -or $Mode -eq "both") {
    Write-Host "  - Open Neovim and run:        :Lazy sync  then  :TSInstall http  and  :checkhealth nuntio"
}
Write-Host ""
