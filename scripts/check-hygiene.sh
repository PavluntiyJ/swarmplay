#!/usr/bin/env bash
set -euo pipefail

# Rejects any 40-character hexadecimal token in repository text files unless it is
# the synthetic placeholder or explicitly listed in .hygiene-allowlist.
# 64-char SHA-256 digests are unaffected because tokens are bounded by non-hex characters.

PLACEHOLDER="0123456789abcdef0123456789abcdef01234567"
ALLOWLIST_FILE=".hygiene-allowlist"

declare -A ALLOWED=()
ALLOWED["$PLACEHOLDER"]=1

if [[ -f "$ALLOWLIST_FILE" ]]; then
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line%%#*}"
    line="${line//[[:space:]]/}"
    if [[ -n "$line" ]]; then
      ALLOWED["${line,,}"]=1
    fi
  done < "$ALLOWLIST_FILE"
fi

if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  mapfile -d '' FILES < <(git ls-files -z --cached --others --exclude-standard)
else
  mapfile -d '' FILES < <(find . -type f -not -path './.git/*' -not -path './target/*' -print0)
fi

status=0
REGEX='(^|[^0-9a-fA-F])([0-9a-fA-F]{40})([^0-9a-fA-F]|$)'
# GitHub Actions pinned by commit (`uses: owner/repo@<sha> # vX.Y.Z`) are the only other
# 40-hex tokens allowed, and only on that exact line shape inside .github/workflows/.
ACTION_PIN_REGEX='^[[:space:]]*(- )?uses:[[:space:]]+[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}[[:space:]]+#[[:space:]]+v[0-9][0-9A-Za-z.-]*[[:space:]]*$'

for file in "${FILES[@]}"; do
  [[ -f "$file" ]] || continue
  [[ "$file" == "$ALLOWLIST_FILE" || "$file" == "./$ALLOWLIST_FILE" ]] && continue
  # Skip binary files safely.
  if ! grep -Iq . "$file" 2>/dev/null; then
    continue
  fi

  is_workflow=0
  if [[ "$file" == .github/workflows/* || "$file" == ./.github/workflows/* ]]; then
    is_workflow=1
  fi

  lineno=0
  while IFS= read -r line || [[ -n "$line" ]]; do
    ((lineno++)) || true
    if [[ "$is_workflow" -eq 1 && "$line" =~ $ACTION_PIN_REGEX ]]; then
      continue
    fi
    rest="$line"
    while [[ "$rest" =~ $REGEX ]]; do
      token="${BASH_REMATCH[2]}"
      lower="${token,,}"
      if [[ -z "${ALLOWED[$lower]:-}" ]]; then
        echo "HYGIENE ERROR: disallowed 40-hex token in ${file}:${lineno}: ${token}" >&2
        status=1
      fi
      # Advance past the matched 40-hex token to check any remaining tokens on the same line.
      match_pos="${rest%%"$token"*}"
      rest="${rest:${#match_pos}+40}"
    done
  done < "$file"
done

if [[ "$status" -ne 0 ]]; then
  echo "Use placeholder $PLACEHOLDER for synthetic examples, or document non-stream checksums in $ALLOWLIST_FILE." >&2
  exit 1
fi

echo "Identifier hygiene check passed."

# --- Naming hygiene (AGENTS.md section 1) ---------------------------------------------
# The upstream protocol vendor's product/brand names must not appear anywhere except the
# single disclaimer line in THIRD_PARTY_NOTICES.md; the link parser uses only the scheme forms.
# Technically required spellings are stripped before matching:
#   - the link scheme itself (`<scheme>://...`, `<scheme>:?...`);
#   - the per-user protocol registry key (`Classes\<scheme>`);
#   - the freedesktop MIME type for the scheme (`x-scheme-handler/<scheme>`), the Linux
#     counterpart of the registry key.
# Identifiers such as `parse_<scheme>_query` or `OUTPACE_ACE_COMPAT` never match because the
# pattern requires a non-word character on both sides. Character classes below keep this
# script from matching its own source.
# Plural forms count too ("...s").
NAMING_REGEX='(^|[^[:alnum:]_])(ac[e][ -]?str[e]ams?|ac[e][ -]?pl[a]yers?)([^[:alnum:]_]|$)'
# Third-party repository names are kept verbatim (ADR 0006 names a compatible engine fork).
# Only the two link forms (`<scheme>://...`, `<scheme>:?...`) are stripped, not `<scheme>:<anything>`.
# The trademark disclaimer is allowed as exactly one line, in THIRD_PARTY_NOTICES.md only.
DISCLAIMER_STRIP='/^Ac[e] Str[e]am is a trademark of its respective owner\. Swarmplay is an independent project/d'
NAMING_STRIP='s#ac[e]str[e]am:(//|\?)[^[:space:]"'"'"'`)<>]*##Ig; s/Classes\\+ac[e]str[e]am//Ig; s#x-scheme-handler/ac[e]str[e]am##Ig; s#open-ott-play/outpace-ac[e]str[e]am##Ig'

naming_status=0
for file in "${FILES[@]}"; do
  [[ -f "$file" ]] || continue
  rel="${file#./}"
  if ! grep -Iq . "$file" 2>/dev/null; then
    continue
  fi
  strip="$NAMING_STRIP"
  [[ "$rel" == "THIRD_PARTY_NOTICES.md" ]] && strip="${strip}; ${DISCLAIMER_STRIP}"
  if hits="$(sed -E "$strip" "$file" | grep -n -i -E "$NAMING_REGEX")"; then
    while IFS= read -r hit; do
      echo "NAMING ERROR: upstream brand name in ${rel}:${hit%%:*}: ${hit#*:}" >&2
    done <<< "$hits"
    naming_status=1
  fi
done

if [[ "$naming_status" -ne 0 ]]; then
  echo "Use neutral wording (\"Swarmplay link\", \"P2P stream\"). Only the link scheme with '://' or ':?', the registry key, the x-scheme-handler MIME type, and the disclaimer in THIRD_PARTY_NOTICES.md are allowed." >&2
  exit 1
fi

echo "Naming hygiene check passed."
