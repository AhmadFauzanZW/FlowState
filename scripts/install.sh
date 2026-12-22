#!/usr/bin/env bash
set -euo pipefail

# FlowState authenticated installer & onboarding helper for Linux x86_64 and macOS aarch64.
# Uses your active web session token in RAM only (never written to disk, URLs, or curl argv).

SERVER="${FORGE_SERVER:-}"
INSTALL_GUI=0
SKIP_ONBOARDING=0
INSTALL_DIR="${HOME}/.local/bin"
MAX_MANIFEST_BYTES=65536
MAX_ASSET_BYTES=268435456

while [[ $# -gt 0 ]]; do
  case "$1" in
    --server)
      [[ $# -ge 2 ]] || { echo "Missing value for --server" >&2; exit 1; }
      SERVER="$2"
      shift 2
      ;;
    --gui)
      INSTALL_GUI=1
      shift
      ;;
    --skip-onboarding)
      SKIP_ONBOARDING=1
      shift
      ;;
    --install-dir)
      [[ $# -ge 2 ]] || { echo "Missing value for --install-dir" >&2; exit 1; }
      INSTALL_DIR="$2"
      shift 2
      ;;
    -h|--help)
      echo "Usage: install.sh [--server URL] [--gui] [--install-dir DIR] [--skip-onboarding]"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

detect_platform() {
  local uname_s uname_m
  uname_s="$(uname -s)"
  uname_m="$(uname -m)"
  case "${uname_s}" in
    Linux) OS="linux" ;;
    Darwin) OS="macos" ;;
    *) echo "Unsupported OS: ${uname_s}" >&2; exit 1 ;;
  esac
  case "${uname_m}" in
    x86_64|amd64) ARCH="x86_64" ;;
    arm64|aarch64) ARCH="aarch64" ;;
    *) echo "Unsupported architecture: ${uname_m}" >&2; exit 1 ;;
  esac
}

validate_origin() {
  local raw="${1%/}"
  if [[ -z "${raw}" ]]; then
    echo "Server URL cannot be empty." >&2
    exit 1
  fi
  local lower
  lower="$(printf '%s' "${raw}" | tr '[:upper:]' '[:lower:]')"
  if [[ "${lower}" =~ ^https://[^/@?#\\[:space:]:]+(:[0-9]{1,5})?$ ]]; then
    CURL_PROTO="=https"
    printf '%s' "${raw}"
    return 0
  fi
  if [[ "${lower}" =~ ^http://(127\.0\.0\.1|localhost|\[::1\])(:[0-9]{1,5})?$ ]]; then
    CURL_PROTO="=http"
    printf '%s' "${raw}"
    return 0
  fi
  echo "Server URL must be a plain HTTPS origin (or loopback HTTP for local development)." >&2
  exit 1
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print tolower($1)}'
  else
    echo "Missing sha256sum/shasum tool." >&2
    exit 1
  fi
}

parse_asset() {
  local manifest_file="$1"
  local component="$2"
  python3 - "$manifest_file" "$OS" "$ARCH" "$component" "$MAX_ASSET_BYTES" <<'PY'
import json, re, sys
data = json.load(open(sys.argv[1], "r", encoding="utf-8"))
latest = data.get("latest")
if not data.get("configured") or not latest:
    sys.exit(2)
os_name, arch, comp, max_bytes = sys.argv[2], sys.argv[3], sys.argv[4], int(sys.argv[5])
version = latest.get("version", "")
if not isinstance(version, str) or not re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,31}", version) or ".." in version:
    sys.exit(4)
for a in latest.get("assets", []):
    if a.get("os") == os_name and a.get("arch") == arch and a.get("component") == comp:
        name = a.get("name", "")
        size = a.get("size")
        sha = a.get("sha256", "")
        if not isinstance(name, str) or not re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,79}", name) or ".." in name:
            sys.exit(4)
        if not isinstance(size, int) or isinstance(size, bool) or size <= 0 or size > max_bytes:
            sys.exit(4)
        if not isinstance(sha, str) or not re.fullmatch(r"[0-9a-f]{64}", sha):
            sys.exit(4)
        print(f"{name}\t{size}\t{sha}\t{version}")
        sys.exit(0)
sys.exit(3)
PY
}

curl_authed() {
  local url="$1"
  local out_file="$2"
  local max_bytes="$3"
  printf 'Authorization: Bearer %s\n' "${SESSION_TOKEN}" | \
    curl -fsS --max-redirs 0 --proto "${CURL_PROTO}" --max-filesize "${max_bytes}" \
      -H @- "${url}" -o "${out_file}"
}

detect_platform
echo ""
echo "FlowState Setup (${OS}/${ARCH})"
echo "-------------------------------"

if [[ -z "${SERVER}" ]]; then
  printf 'FlowState server URL (e.g. https://flowstate.chronaxis.id): '
  read -r SERVER
fi
CURL_PROTO="=https"
ORIGIN="$(validate_origin "${SERVER}")"
if [[ "${ORIGIN}" == http://* ]]; then
  CURL_PROTO="=http"
fi

if [[ "${INSTALL_GUI}" -eq 0 && -t 0 ]]; then
  printf 'Also install FlowState Desktop GUI? [y/N]: '
  read -r gui_ans
  if [[ "${gui_ans}" =~ ^[Yy] ]]; then
    INSTALL_GUI=1
  fi
fi

SESSION_TOKEN="${FORGE_SESSION:-}"
unset FORGE_SESSION
if [[ -z "${SESSION_TOKEN}" ]]; then
  printf 'Paste your FlowState web session token (hidden, RAM only): '
  read -r -s SESSION_TOKEN
  echo ""
fi
if [[ ! "${SESSION_TOKEN}" =~ ^flowstate_session_v1_[0-9a-f]{64}$ ]]; then
  echo "A valid FlowState web session token (flowstate_session_v1_ + 64 lowercase hex) is required." >&2
  exit 1
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"; unset SESSION_TOKEN' EXIT

MANIFEST="${TMP_DIR}/manifest.json"
curl_authed "${ORIGIN}/api/v1/releases" "${MANIFEST}" "${MAX_MANIFEST_BYTES}"

download_component() {
  local component="$1"
  local dest_name="$2"
  local info rc=0
  info="$(parse_asset "${MANIFEST}" "${component}")" || rc=$?
  if [[ "${rc}" -eq 2 ]]; then
    echo "No release bundle is currently published on ${ORIGIN}." >&2
    exit 1
  elif [[ "${rc}" -eq 4 ]]; then
    echo "Release manifest failed safety validation." >&2
    exit 1
  elif [[ "${rc}" -ne 0 ]]; then
    echo "No ${OS}/${ARCH} ${component} binary in manifest; skipping." >&2
    return 1
  fi
  local name size expected_sha version
  IFS=$'\t' read -r name size expected_sha version <<< "${info}"
  local tmp_bin="${TMP_DIR}/download.tmp"
  rm -f "${tmp_bin}"
  echo "Downloading ${name} (${version})..."
  curl_authed "${ORIGIN}/api/v1/releases/latest/${name}" "${tmp_bin}" "${MAX_ASSET_BYTES}"
  local actual_sha actual_size
  actual_sha="$(sha256_file "${tmp_bin}")"
  actual_size="$(wc -c < "${tmp_bin}" | tr -d ' ')"
  if [[ "${actual_size}" != "${size}" ]]; then
    echo "Size mismatch for ${name}! Expected ${size}, got ${actual_size}." >&2
    exit 1
  fi
  if [[ "${actual_sha}" != "${expected_sha}" ]]; then
    echo "SHA-256 mismatch for ${name}! Expected ${expected_sha}, got ${actual_sha}." >&2
    exit 1
  fi
  mkdir -p "${INSTALL_DIR}"
  chmod 0755 "${tmp_bin}"
  mv -f "${tmp_bin}" "${INSTALL_DIR}/${dest_name}"
  echo "  Verified SHA-256 OK -> ${INSTALL_DIR}/${dest_name}"
  return 0
}

download_component "cli" "flow"
if [[ "${INSTALL_GUI}" -eq 1 ]]; then
  download_component "desktop" "flowstate-desktop" || true
fi

unset SESSION_TOKEN

if [[ ":${PATH}:" != *":${INSTALL_DIR}:"* ]]; then
  echo ""
  echo "Add ${INSTALL_DIR} to your PATH (for example in ~/.bashrc or ~/.zshrc):"
  echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
fi

if [[ "${SKIP_ONBOARDING}" -eq 0 ]]; then
  echo ""
  echo "Installation complete! Next steps:"
  echo "  1. Create a scoped CLI token on ${ORIGIN} -> Token CLI."
  echo "  2. In your project terminal:"
  echo "       export FORGE_SERVER=\"${ORIGIN}\""
  echo "       export FORGE_TOKEN=\"<your-pat-token>\""
  echo "       flow init"
  echo "       flow ignore init --detect"
  echo "       flow connect"
  echo "       flow add ."
  echo "       flow commit -m \"initial commit\""
  echo "       flow push"
fi
