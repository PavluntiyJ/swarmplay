#!/usr/bin/env bash
set -euo pipefail

# Downloads and SHA-256 verifies pinned third-party binaries/assets from third-party.toml.
# Stages:
#   - outpace -> <out_dir>/outpace
#   - uosc (scripts/uosc/, fonts/, keeping only ziggy-linux in scripts/uosc/bin/) -> <out_dir>/mpv-config/
#     while keeping Swarmplay's assets/mpv-config/script-opts/uosc.conf authoritative.
#   - with --appimage-tools: appimagetool + type 2 runtime -> <out_dir>/appimage/
#   - with --sources: copyleft source archives attached to every release -> <out_dir>/sources/

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
MANIFEST_PATH="${REPO_ROOT}/third-party.toml"
OUT_DIR="vendor"
APPIMAGE_TOOLS=0
SOURCES=0

usage() {
  cat <<'EOF'
Usage: fetch-third-party.sh [--out-dir <dir>] [--manifest <path>] [--appimage-tools] [--sources]
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --out-dir)
      [[ $# -ge 2 ]] || { echo "Missing value for --out-dir" >&2; exit 2; }
      OUT_DIR="$2"
      shift 2
      ;;
    --manifest)
      [[ $# -ge 2 ]] || { echo "Missing value for --manifest" >&2; exit 2; }
      MANIFEST_PATH="$2"
      shift 2
      ;;
    --appimage-tools)
      APPIMAGE_TOOLS=1
      shift
      ;;
    --sources)
      SOURCES=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

[[ -f "$MANIFEST_PATH" ]] || { echo "Manifest not found: $MANIFEST_PATH" >&2; exit 1; }

if command -v python3 >/dev/null 2>&1; then
  PYTHON_BIN="python3"
elif command -v python >/dev/null 2>&1; then
  PYTHON_BIN="python"
else
  echo "python3 or python is required to parse third-party.toml" >&2
  exit 1
fi

read_toml_value() {
  local section="$1"
  local key="$2"
  "$PYTHON_BIN" - "$MANIFEST_PATH" "$section" "$key" <<'PY'
import sys

path, section, key = sys.argv[1], sys.argv[2], sys.argv[3]

try:
    import tomllib  # Python 3.11+
    with open(path, "rb") as fh:
        data = tomllib.load(fh)
except ModuleNotFoundError:
    data = {}
    current = None
    with open(path, "r", encoding="utf-8") as fh:
        for raw in fh:
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            if line.startswith("[") and line.endswith("]"):
                current = line[1:-1].strip()
                data.setdefault(current, {})
                continue
            if "=" in line and current is not None:
                k, v = line.split("=", 1)
                k = k.strip()
                v = v.strip()
                if v.startswith('"') and '"' in v[1:]:
                    v = v[1:v.index('"', 1)]
                elif v.startswith("'") and "'" in v[1:]:
                    v = v[1:v.index("'", 1)]
                else:
                    v = v.split("#", 1)[0].strip()
                data[current][k] = v

sec = data.get(section, {})
val = sec.get(key)
if val is None:
    sys.exit(1)
val = str(val)
# Expand manifest templates; {version} first because `tag` may be "v{version}".
resolved = {}
for name in ("version", "tag", "repository"):
    raw = str(sec.get(name, ""))
    for done, value in resolved.items():
        raw = raw.replace("{" + done + "}", value)
    resolved[name] = raw
for name, value in resolved.items():
    val = val.replace("{" + name + "}", value)
if "{" in val and "}" in val:
    sys.stderr.write("unresolved template in [%s].%s: %s\n" % (section, key, val))
    sys.exit(1)
print(val)
PY
}

sha256_file() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print tolower($1)}'
  else
    "$PYTHON_BIN" - "$file" <<'PY'
import hashlib, sys
h = hashlib.sha256()
with open(sys.argv[1], "rb") as fh:
    for chunk in iter(lambda: fh.read(65536), b""):
        h.update(chunk)
print(h.hexdigest().lower())
PY
  fi
}

download_and_verify() {
  local url="$1"
  local expected_sha="$2"
  local dest="$3"

  if [[ "$url" =~ (^|/)latest([/?#]|$) ]]; then
    echo "Refusing unpinned 'latest' URL: $url" >&2
    exit 1
  fi

  local tmp="${dest}.tmp.$$"
  echo "Downloading ${url} ..."
  curl -fsSL --proto =https --tlsv1.2 --retry 3 --retry-delay 3 "$url" -o "$tmp"

  local actual_sha
  actual_sha="$(sha256_file "$tmp")"
  local expected_lower="${expected_sha,,}"

  if [[ "$actual_sha" != "$expected_lower" ]]; then
    rm -f "$tmp"
    echo "SHA-256 mismatch for ${url}" >&2
    echo "  expected: ${expected_lower}" >&2
    echo "  actual:   ${actual_sha}" >&2
    exit 1
  fi

  mv -f "$tmp" "$dest"
}

extract_zip() {
  local archive="$1"
  local dest="$2"
  if command -v unzip >/dev/null 2>&1; then
    unzip -q -o "$archive" -d "$dest"
  else
    "$PYTHON_BIN" - "$archive" "$dest" <<'PY'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "r") as zf:
    zf.extractall(sys.argv[2])
PY
  fi
}

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

WORK_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "$WORK_DIR"
}
trap cleanup EXIT

# 1. Stage Outpace (Linux x86_64)
OUTPACE_URL="$(read_toml_value outpace linux_x64_url)"
OUTPACE_SHA="$(read_toml_value outpace linux_x64_sha256)"
OUTPACE_TAR="${WORK_DIR}/outpace.tar.gz"
OUTPACE_EXTRACT="${WORK_DIR}/outpace-extract"

download_and_verify "$OUTPACE_URL" "$OUTPACE_SHA" "$OUTPACE_TAR"
mkdir -p "$OUTPACE_EXTRACT"
tar -xzf "$OUTPACE_TAR" -C "$OUTPACE_EXTRACT"

OUTPACE_BIN="$(find "$OUTPACE_EXTRACT" -type f -name 'outpace' | head -n 1)"
if [[ -z "$OUTPACE_BIN" ]]; then
  echo "outpace binary not found inside downloaded archive" >&2
  exit 1
fi
install -m 0755 "$OUTPACE_BIN" "${OUT_DIR}/outpace"
echo "Staged outpace -> ${OUT_DIR}/outpace"

# 2. Stage uosc into <out_dir>/mpv-config/
UOSC_URL="$(read_toml_value uosc zip_url)"
UOSC_SHA="$(read_toml_value uosc zip_sha256)"
UOSC_ZIP="${WORK_DIR}/uosc.zip"
UOSC_EXTRACT="${WORK_DIR}/uosc-extract"

download_and_verify "$UOSC_URL" "$UOSC_SHA" "$UOSC_ZIP"
mkdir -p "$UOSC_EXTRACT"
extract_zip "$UOSC_ZIP" "$UOSC_EXTRACT"

# Strip non-Linux ziggy helper binaries from scripts/uosc/bin/
UOSC_BIN_DIR="${UOSC_EXTRACT}/scripts/uosc/bin"
if [[ -d "$UOSC_BIN_DIR" ]]; then
  find "$UOSC_BIN_DIR" -maxdepth 1 -type f ! -name 'ziggy-linux' -delete
  if [[ -f "${UOSC_BIN_DIR}/ziggy-linux" ]]; then
    chmod 0755 "${UOSC_BIN_DIR}/ziggy-linux"
  fi
fi

# Never overwrite Swarmplay's authoritative uosc.conf with upstream zip contents.
rm -f "${UOSC_EXTRACT}/script-opts/uosc.conf"

MPV_CONFIG_DEST="${OUT_DIR}/mpv-config"
mkdir -p "$MPV_CONFIG_DEST"

for subdir in scripts fonts; do
  if [[ -d "${UOSC_EXTRACT}/${subdir}" ]]; then
    mkdir -p "${MPV_CONFIG_DEST}/${subdir}"
    cp -a "${UOSC_EXTRACT}/${subdir}/." "${MPV_CONFIG_DEST}/${subdir}/"
  fi
done

REPO_UOSC_CONF="${REPO_ROOT}/assets/mpv-config/script-opts/uosc.conf"
if [[ -f "$REPO_UOSC_CONF" ]]; then
  mkdir -p "${MPV_CONFIG_DEST}/script-opts"
  cp -f "$REPO_UOSC_CONF" "${MPV_CONFIG_DEST}/script-opts/uosc.conf"
fi

echo "Staged uosc -> ${MPV_CONFIG_DEST}"

# 3. Optional: pinned AppImage build tools (build-time only; the runtime ends up in the AppImage).
if [[ "$APPIMAGE_TOOLS" -eq 1 ]]; then
  APPIMAGE_DEST="${OUT_DIR}/appimage"
  mkdir -p "$APPIMAGE_DEST"
  download_and_verify "$(read_toml_value appimagetool url)" "$(read_toml_value appimagetool sha256)" \
    "${WORK_DIR}/appimagetool"
  install -m 0755 "${WORK_DIR}/appimagetool" "${APPIMAGE_DEST}/appimagetool"
  download_and_verify "$(read_toml_value appimage_runtime url)" "$(read_toml_value appimage_runtime sha256)" \
    "${WORK_DIR}/runtime-x86_64"
  install -m 0644 "${WORK_DIR}/runtime-x86_64" "${APPIMAGE_DEST}/runtime-x86_64"
  echo "Staged AppImage tools -> ${APPIMAGE_DEST}"
fi

# 4. Optional: corresponding source archives for the bundled copyleft components, under the
# file names used on GitHub Releases (THIRD_PARTY_NOTICES.md, docs/releasing.md).
if [[ "$SOURCES" -eq 1 ]]; then
  SOURCES_DEST="${OUT_DIR}/sources"
  mkdir -p "$SOURCES_DEST"
  fetch_source() {
    local section="$1" url_key="$2" sha_key="$3" name="$4"
    download_and_verify "$(read_toml_value "$section" "$url_key")" \
      "$(read_toml_value "$section" "$sha_key")" "${WORK_DIR}/${name}"
    install -m 0644 "${WORK_DIR}/${name}" "${SOURCES_DEST}/${name}"
  }
  fetch_source outpace source_url source_sha256 "outpace-v$(read_toml_value outpace version)-src.tar.gz"
  fetch_source uosc source_url source_sha256 "uosc-$(read_toml_value uosc version)-src.tar.gz"
  fetch_source appimage_runtime source_url source_sha256 \
    "type2-runtime-$(read_toml_value appimage_runtime version)-src.tar.gz"
  fetch_source appimage_runtime libfuse_source_url libfuse_source_sha256 \
    "fuse-$(read_toml_value appimage_runtime libfuse_version).tar.xz"
  echo "Staged source archives -> ${SOURCES_DEST}"
fi
