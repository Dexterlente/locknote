#!/usr/bin/env bash
set -euo pipefail

if [[ $(uname -s) != Linux ]]; then
    printf '%s\n' 'This launcher installer requires Linux.' >&2
    exit 1
fi

project=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
install_root=${LOCKNOTE_INSTALL_ROOT:-"$HOME/.local"}
data_root=${XDG_DATA_HOME:-"$HOME/.local/share"}
if [[ $data_root != /* ]]; then
    data_root="$HOME/.local/share"
fi

launcher="$data_root/applications/locknote.desktop"
icons="$data_root/icons/hicolor/256x256/apps"
icon="$icons/locknote.png"
executable="$install_root/bin/locknote"
case $executable in
    *'='* | *$'\n'* | *$'\r'*)
        printf '%s\n' 'Choose an install path without equals signs or line breaks.' >&2
        exit 1
        ;;
esac
if [[ $install_root != /* ]]; then
    printf '%s\n' 'LOCKNOTE_INSTALL_ROOT must be an absolute path.' >&2
    exit 1
fi

cargo install --locked --path "$project" --root "$install_root"
install -d -- "$(dirname -- "$launcher")" "$icons"
install -m 644 -- "$project/assets/locknote.png" "$icon"

# Resolve the icon directly, including when the desktop's theme cache is stale.
icon=${icon//\\/\\\\}
icon=${icon//$'\n'/\\n}
icon=${icon//$'\r'/\\r}
icon=${icon//$'\t'/\\t}

# The desktop entry unescapes its string value before parsing the Exec command.
executable=${executable//\\/\\\\\\\\}
executable=${executable//\"/\\\\\"}
executable=${executable//\$/\\\\\$}
backtick=$'\x60'
executable=${executable//"$backtick"/\\\\$backtick}
executable=${executable//%/%%}
printf '%s\n' \
    '[Desktop Entry]' \
    'Type=Application' \
    'Name=Locknote' \
    'Comment=Keep encrypted notes on this device' \
    "Exec=\"${executable}\"" \
    "Icon=$icon" \
    'Terminal=false' \
    'Categories=Office;' \
    'StartupWMClass=locknote' > "$launcher"
printf '%s\n' 'Locknote is ready in your applications menu.'
