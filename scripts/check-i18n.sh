#!/usr/bin/env bash
# ==============================================================================
# scripts/check-i18n.sh
# Проверяет целостность переводов Gettext (.po и .mo) для ru и en.
# ==============================================================================

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

if ! command -v msgfmt >/dev/null 2>&1; then
    echo "ERROR: msgfmt (gettext) not found." >&2
    exit 1
fi

FAILED=0

for lang in ru en; do
    po_file="po/${lang}.po"
    mo_file="locale/${lang}/LC_MESSAGES/vrxx.mo"

    if [ ! -f "$po_file" ]; then
        echo "ERROR: Missing $po_file" >&2
        FAILED=1
        continue
    fi
    if [ ! -f "$mo_file" ]; then
        echo "ERROR: Missing compiled $mo_file" >&2
        FAILED=1
        continue
    fi

    stats=$(msgfmt --check --statistics -o /dev/null "$po_file" 2>&1)
    echo "[$lang] $stats"
    if echo "$stats" | grep -qE "untranslated|fuzzy"; then
        echo "ERROR: $po_file contains untranslated or fuzzy strings!" >&2
        FAILED=1
    fi
done

if [ "$FAILED" -ne 0 ]; then
    exit 1
fi

echo "OK: All i18n catalogs (ru, en) are valid and fully translated."
