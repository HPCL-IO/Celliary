#!/bin/sh
# Optional per-user installation from the unpacked Linux archive.
set -eu
cd -- "$(dirname -- "$0")"
app=io.hpcl.Celliary.Connect
data=${XDG_DATA_HOME:-"$HOME/.local/share"}
dest="$HOME/.local/lib/celliary"
case "$HOME" in
    /*) ;;
    *) echo "HOME must be an absolute path." >&2; exit 1 ;;
esac
# Only insert a literal quoted path into the desktop entry.
case "$dest" in
    *'"'*|*'\'*|*'$'*|*'`'*|*'%'*|*[[:cntrl:]]*)
        echo "Unsupported desktop entry path. Run ./celliary-connect directly." >&2
        exit 1 ;;
esac

install -d "$dest" "$data/applications" "$data/icons/hicolor/scalable/apps"
binary=$(mktemp "$dest/.connect.XXXXXXXX")
entry=$(mktemp "$data/applications/.$app.XXXXXXXX")
trap 'rm -f -- "$binary" "$entry"' EXIT
install -m 0755 celliary-connect "$binary"
install -m 0644 celliary.svg "$data/icons/hicolor/scalable/apps/$app.svg"
cat > "$entry" <<EOF
[Desktop Entry]
Type=Application
Name=Celliary Connect
Comment=Open the private Celliary panel
Exec="$dest/celliary-connect"
Icon=$app
Terminal=false
Categories=Network;System;
Actions=Switch;Disconnect;

[Desktop Action Switch]
Name=Switch profile
Exec="$dest/celliary-connect" --switch-profile

[Desktop Action Disconnect]
Name=Disconnect and exit
Exec="$dest/celliary-connect" --disconnect
EOF
chmod 0644 "$entry"
mv -f -- "$binary" "$dest/celliary-connect"
mv -f -- "$entry" "$data/applications/$app.desktop"
echo "Celliary Connect is available in your applications menu."
