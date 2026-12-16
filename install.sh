#!/usr/bin/env bash
# Nuntio Installer (macOS & Linux)
# Supports:
#   1) Standalone app only (`nuntio` CLI & TUI binary)
#   2) Neovim / LazyVim plugin setup only (`lua/plugins/nuntio.lua`)
#   3) Both (binary + LazyVim setup wired with `transport = "native"`)
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/ericklima-ca/nuntio.nvim/main/install.sh | bash
#   curl -fsSL https://raw.githubusercontent.com/ericklima-ca/nuntio.nvim/main/install.sh | bash -s -- --both
#   ./install.sh --standalone | --lazyvim | --both [--version v1.5.0-beta.1] [--install-dir DIR] [--nvim-config DIR] [--force]

set -euo pipefail

REPO="ericklima-ca/nuntio.nvim"
MODE="${NUNTIO_MODE:-}"
VERSION="${NUNTIO_VERSION:-}"
INSTALL_DIR="${NUNTIO_INSTALL_DIR:-$HOME/.local/bin}"
NVIM_APP="${NVIM_APPNAME:-nvim}"
NVIM_CONFIG_DIR="${NUNTIO_NVIM_CONFIG:-${XDG_CONFIG_HOME:-$HOME/.config}/${NVIM_APP}}"
FORCE=0
ASSUME_YES=0
TMPDIR_WORK=""

cleanup() {
  if [[ -n "${TMPDIR_WORK:-}" && -d "$TMPDIR_WORK" ]]; then
    rm -rf "$TMPDIR_WORK"
  fi
}
trap cleanup EXIT

# Colors when outputting to a terminal
if [[ -t 1 ]]; then
  C_RESET='\033[0m'
  C_BOLD='\033[1m'
  C_ACCENT='\033[38;5;111m'
  C_GREEN='\033[38;5;114m'
  C_YELLOW='\033[38;5;221m'
  C_RED='\033[38;5;210m'
  C_MUTED='\033[38;5;245m'
else
  C_RESET='' C_BOLD='' C_ACCENT='' C_GREEN='' C_YELLOW='' C_RED='' C_MUTED=''
fi

info()  { printf "${C_ACCENT}==>${C_RESET} ${C_BOLD}%s${C_RESET}\n" "$*"; }
ok()    { printf "${C_GREEN}  ✓${C_RESET} %s\n" "$*"; }
warn()  { printf "${C_YELLOW}  !${C_RESET} %s\n" "$*"; }
err()   { printf "${C_RED}Error:${C_RESET} %s\n" "$*" >&2; exit 1; }

usage() {
  cat <<'EOF'
Nuntio Installer (macOS & Linux)

Usage:
  install.sh [OPTIONS]

Modes (prompted interactively if omitted):
  --standalone          Install the standalone `nuntio` TUI/CLI binary only
  --lazyvim             Configure Neovim / LazyVim (`lua/plugins/nuntio.lua`) only
  --both                Install the standalone binary AND configure LazyVim (`transport = "native"`)

Options:
  --version TAG         Install a specific GitHub release tag (e.g. v1.5.0-beta.1)
  --install-dir DIR     Binary destination directory (default: ~/.local/bin)
  --nvim-config DIR     Neovim config root (default: $XDG_CONFIG_HOME/$NVIM_APPNAME or ~/.config/nvim)
  --force               Overwrite existing lua/plugins/nuntio.lua without prompting
  -y, --yes             Accept non-destructive defaults without prompting
  -h, --help            Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --standalone) MODE="standalone"; shift ;;
    --lazyvim|--nvim) MODE="lazyvim"; shift ;;
    --both) MODE="both"; shift ;;
    --version)
      [[ $# -ge 2 ]] || err "--version requires a tag argument"
      VERSION="$2"; shift 2 ;;
    --install-dir)
      [[ $# -ge 2 ]] || err "--install-dir requires a directory argument"
      INSTALL_DIR="$2"; shift 2 ;;
    --nvim-config)
      [[ $# -ge 2 ]] || err "--nvim-config requires a directory argument"
      NVIM_CONFIG_DIR="$2"; shift 2 ;;
    --force) FORCE=1; shift ;;
    -y|--yes) ASSUME_YES=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) err "Unknown option: $1 (run with --help for usage)" ;;
  esac
done

prompt_tty() {
  local prompt_text="$1"
  local reply=""
  if [[ -r /dev/tty ]]; then
    printf "%b" "$prompt_text" >/dev/tty
    IFS= read -r reply </dev/tty || true
  elif [[ -t 0 ]]; then
    printf "%b" "$prompt_text"
    IFS= read -r reply || true
  fi
  printf '%s' "$reply"
}

choose_mode() {
  if [[ -n "$MODE" ]]; then
    return
  fi

  if [[ ! -r /dev/tty && ! -t 0 ]]; then
    err "Non-interactive shell detected. Pass one of: --standalone, --lazyvim, or --both"
  fi

  printf "\n"
  printf "${C_ACCENT}${C_BOLD}  ◆ NUNTIO${C_RESET} ${C_YELLOW}beta${C_RESET}  ${C_MUTED}— Local-first API Workbench & Neovim Plugin${C_RESET}\n\n"
  printf "  Choose what to install:\n"
  printf "    ${C_BOLD}1)${C_RESET} Standalone app only       ${C_MUTED}(nuntio TUI & CLI binary)${C_RESET}\n"
  printf "    ${C_BOLD}2)${C_RESET} Neovim / LazyVim only     ${C_MUTED}(lua/plugins/nuntio.lua)${C_RESET}\n"
  printf "    ${C_BOLD}3)${C_RESET} Both (Recommended)        ${C_MUTED}(nuntio binary + LazyVim with native transport)${C_RESET}\n\n"

  local choice
  choice="$(prompt_tty "  Select [1-3] (default 3): ")"
  case "${choice:-3}" in
    1) MODE="standalone" ;;
    2) MODE="lazyvim" ;;
    3) MODE="both" ;;
    *) err "Invalid selection '${choice}'. Expected 1, 2, or 3." ;;
  esac
  printf "\n"
}

detect_target() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Darwin)
      case "$arch" in
        arm64|aarch64) printf 'aarch64-apple-darwin' ;;
        x86_64|amd64)  printf 'x86_64-apple-darwin' ;;
        *) err "Unsupported macOS architecture: $arch" ;;
      esac
      ;;
    Linux)
      case "$arch" in
        x86_64|amd64)  printf 'x86_64-unknown-linux-gnu' ;;
        aarch64|arm64) printf 'aarch64-unknown-linux-gnu' ;;
        *) err "Unsupported Linux architecture: $arch" ;;
      esac
      ;;
    *)
      err "Unsupported OS: $os (for Windows, use install.ps1)"
      ;;
  esac
}

verify_sha256() {
  local file_path="$1"
  local sums_file="$2"
  local asset_name="$3"

  local expected actual
  expected="$(awk -v name="$asset_name" '$2 == name { print $1; exit }' "$sums_file")"
  if [[ -z "$expected" ]]; then
    err "Checksum for '${asset_name}' not found in SHA256SUMS.txt"
  fi

  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$file_path" | awk '{ print $1 }')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$file_path" | awk '{ print $1 }')"
  else
    warn "Neither sha256sum nor shasum found; skipping checksum verification"
    return 0
  fi

  if [[ "$actual" != "$expected" ]]; then
    err "SHA-256 verification failed for ${asset_name} (expected ${expected}, got ${actual})"
  fi
  ok "SHA-256 verified (${expected:0:12}…)"
}

install_binary() {
  command -v curl >/dev/null 2>&1 || err "curl is required to download Nuntio"
  command -v tar >/dev/null 2>&1 || err "tar is required to extract Nuntio"

  local target asset_url tag asset_name sums_url
  target="$(detect_target)"
  info "Installing standalone Nuntio binary (${target})..."

  if [[ -n "$VERSION" ]]; then
    tag="$VERSION"
    asset_name="nuntio-${tag}-${target}.tar.gz"
    asset_url="https://github.com/${REPO}/releases/download/${tag}/${asset_name}"
  else
    local releases_json
    releases_json="$(curl -fsSL -H "Accept: application/vnd.github+json" \
      "https://api.github.com/repos/${REPO}/releases?per_page=20")" \
      || err "Failed to query GitHub Releases for ${REPO}"

    asset_url="$(printf '%s\n' "$releases_json" \
      | grep -Eo "https://github\.com/${REPO}/releases/download/[^\"/]+/nuntio-[^\"/]+-${target}\.tar\.gz" \
      | head -n 1 || true)"
    if [[ -z "$asset_url" ]]; then
      err "No prebuilt release binary found for target '${target}' on ${REPO}. Build from source with: cargo install --git https://github.com/${REPO} --locked nuntio"
    fi
    asset_name="${asset_url##*/}"
    tag="$(printf '%s' "$asset_url" | sed -E "s#^https://github\.com/${REPO}/releases/download/([^/]+)/.*#\1#")"
  fi

  sums_url="https://github.com/${REPO}/releases/download/${tag}/SHA256SUMS.txt"
  ok "Selected release: ${tag}"

  TMPDIR_WORK="$(mktemp -d)"

  info "Downloading ${asset_name}..."
  curl -fL --progress-bar "$asset_url" -o "${TMPDIR_WORK}/${asset_name}" \
    || err "Failed to download ${asset_url}"
  curl -fsSL "$sums_url" -o "${TMPDIR_WORK}/SHA256SUMS.txt" \
    || err "Failed to download ${sums_url}"

  verify_sha256 "${TMPDIR_WORK}/${asset_name}" "${TMPDIR_WORK}/SHA256SUMS.txt" "$asset_name"

  tar -xzf "${TMPDIR_WORK}/${asset_name}" -C "$TMPDIR_WORK"
  local extracted_bin
  extracted_bin="$(find "$TMPDIR_WORK" -type f -name 'nuntio' | head -n 1 || true)"
  [[ -n "$extracted_bin" ]] || err "Archive did not contain a 'nuntio' binary"

  mkdir -p "$INSTALL_DIR"
  install -m 0755 "$extracted_bin" "${INSTALL_DIR}/nuntio"
  ok "Installed binary to ${INSTALL_DIR}/nuntio"

  if "${INSTALL_DIR}/nuntio" --version >/dev/null 2>&1; then
    ok "Verified: $("${INSTALL_DIR}/nuntio" --version)"
  fi

  case ":${PATH}:" in
    *":${INSTALL_DIR}:"*)
      ok "${INSTALL_DIR} is already on PATH"
      ;;
    *)
      warn "${INSTALL_DIR} is not currently on your PATH."
      local shell_name rc_hint
      shell_name="$(basename "${SHELL:-sh}")"
      case "$shell_name" in
        zsh)  rc_hint="$HOME/.zshrc" ;;
        bash) rc_hint="$HOME/.bashrc" ;;
        fish) rc_hint="$HOME/.config/fish/config.fish" ;;
        *)    rc_hint="your shell profile" ;;
      esac
      if [[ "$shell_name" == "fish" ]]; then
        printf "    Run: ${C_BOLD}fish_add_path %s${C_RESET}\n" "$INSTALL_DIR"
      else
        printf "    Add to %s:\n" "$rc_hint"
        printf "      ${C_BOLD}export PATH=\"%s:\$PATH\"${C_RESET}\n" "$INSTALL_DIR"
      fi
      ;;
  esac
}

render_lazyvim_spec() {
  local use_native="$1"
  local opts_block
  if [[ "$use_native" == "1" ]]; then
    local native_line=""
    case ":${PATH}:" in
      *":${INSTALL_DIR}:"*)
        opts_block='  opts = {
    transport = "native",
  },'
        ;;
      *)
        native_line="${INSTALL_DIR}/nuntio"
        opts_block="  opts = {
    transport = \"native\",
    native_path = \"${native_line}\",
  },"
        ;;
    esac
  else
    opts_block='  opts = {},'
  fi

  cat <<EOF
return {
  "ericklima-ca/nuntio.nvim",
  ft = { "http", "rest" },
  cmd = { "Nuntio", "NuntioFormat" },
${opts_block}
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
EOF
}

install_lazyvim() {
  local use_native="$1"
  local plugins_dir="${NVIM_CONFIG_DIR}/lua/plugins"
  local target_file="${plugins_dir}/nuntio.lua"

  info "Configuring Neovim / LazyVim plugin spec..."

  if [[ ! -d "$plugins_dir" ]]; then
    if [[ "$ASSUME_YES" == "1" || "$FORCE" == "1" ]]; then
      mkdir -p "$plugins_dir"
    elif [[ -r /dev/tty || -t 0 ]]; then
      warn "LazyVim plugins directory not found at ${plugins_dir}"
      local create_ans
      create_ans="$(prompt_tty "  Create ${plugins_dir} and write nuntio.lua? [Y/n]: ")"
      case "${create_ans:-Y}" in
        y|Y|yes|YES) mkdir -p "$plugins_dir" ;;
        *)
          warn "Skipped writing file. Copy this spec into your lazy.nvim config:"
          printf "\n"
          render_lazyvim_spec "$use_native"
          printf "\n"
          return
          ;;
      esac
    else
      mkdir -p "$plugins_dir"
    fi
  fi

  if [[ -f "$target_file" && "$FORCE" != "1" ]]; then
    if [[ "$ASSUME_YES" != "1" && ( -r /dev/tty || -t 0 ) ]]; then
      warn "Existing plugin config found at ${target_file}"
      local overwrite_ans
      overwrite_ans="$(prompt_tty "  Overwrite ${target_file}? [y/N]: ")"
      case "${overwrite_ans:-N}" in
        y|Y|yes|YES) ;;
        *)
          warn "Kept existing ${target_file} untouched."
          return
          ;;
      esac
    else
      warn "Existing ${target_file} left untouched (pass --force to overwrite)."
      return
    fi
  fi

  render_lazyvim_spec "$use_native" > "$target_file"
  ok "Wrote LazyVim plugin spec to ${target_file}"
  if [[ "$use_native" == "1" ]]; then
    ok "Enabled native Rust transport (HTTP/2, SSE, unary & streaming gRPC)"
  else
    ok "Configured default curl transport (no standalone binary required)"
  fi
}

main() {
  choose_mode

  case "$MODE" in
    standalone)
      install_binary
      ;;
    lazyvim)
      install_lazyvim 0
      ;;
    both)
      install_binary
      printf "\n"
      install_lazyvim 1
      ;;
    *)
      err "Invalid mode: $MODE"
      ;;
  esac

  printf "\n${C_GREEN}${C_BOLD}Done!${C_RESET}\n"
  if [[ "$MODE" == "standalone" || "$MODE" == "both" ]]; then
    printf "  • Launch the standalone TUI:  ${C_BOLD}nuntio tui${C_RESET}\n"
  fi
  if [[ "$MODE" == "lazyvim" || "$MODE" == "both" ]]; then
    printf "  • Open Neovim and run:        ${C_BOLD}:Lazy sync${C_RESET}  then  ${C_BOLD}:TSInstall http${C_RESET}  and  ${C_BOLD}:checkhealth nuntio${C_RESET}\n"
  fi
  printf "\n"
}

main
