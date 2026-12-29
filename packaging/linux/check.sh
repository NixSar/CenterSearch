#!/bin/bash
# Installs, updates, changes and removes the package in target/release-files
# with both choices, and checks each time that the service answers. Only for
# an account without CenterSearch; needs sudo.
set -euo pipefail
app=~/.local/opt/centersearch
data=~/.local/share/centersearch
own=~/.config/centersearch
entry=~/.local/share/applications/centersearch.desktop
unit=~/.config/systemd/user/centersearch.service
user=$(id -u)
export XDG_RUNTIME_DIR=/run/user/$user
for there in "$app" "$data" "$own" /opt/centersearch /opt/centersearch-access; do
    [ ! -e "$there" ] || { echo "CenterSearch is on this computer already: $there" >&2; exit 1; }
done
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -xzf target/release-files/*.tar.gz -C "$work"
setup=$(echo "$work"/*/centersearch-setup)
access=$(echo "$work"/*/files/centersearch-access)

fault() { echo "$*" >&2; systemctl --user status centersearch --no-pager -n 30 >&2 || true; exit 1; }
# 2: a service runs and lets this account search.
answers() {
    for _ in $(seq 30); do
        local found=0
        "$app/centersearch-service" check || found=$?
        [ $found = 2 ] && return
        sleep 1
    done
    fault "the service does not answer"
}
installed() {
    answers
    [ "$("$app/centersearch-service" choice)" = "$1" ] || fault "not installed with $1"
    for f in centersearch-tray centersearch-setup preview/centersearch-preview preview/libpdfium.so \
        preview/libavcodec.so.62 plugins/ocr.csplugin plugins/documents.csplugin licenses/CREDITS.md \
        licenses/rust-libraries.txt; do
        [ -f "$app/$f" ] || fault "$f is missing"
    done
    grep -q "$app/centersearch-tray" "$entry" || fault "it is not in the applications menu"
}
gone() {
    for f in "$app" "$entry" "$unit"; do [ ! -e "$f" ] || fault "$f is still there"; done
}

echo "== refused as root"
if sudo "$setup" --user-rights; then fault "installed as root"; fi

echo "== with user rights"
"$setup" --user-rights
installed user-rights
[ ! -e /opt/centersearch-access ] || fault "the access service is there"
"$setup" --user-rights
installed user-rights

echo "== changed to administrator rights"
touch "$own"/{searches.toml,my.key}
if "$setup" --administrator-rights; then fault "the index went without a yes"; fi
installed user-rights
# What the installer has an administrator confirm.
sudo "$access" install "$user"
"$setup" --administrator-rights --delete-index
installed administrator-rights
[ -e "$own/searches.toml" ] || fault "the saved searches are gone"
"$setup" --administrator-rights
installed administrator-rights

echo "== removed, first keeping the index"
sudo "$access" remove "$user"
[ ! -e /opt/centersearch-access ] || fault "the access service is still there"
"$app/centersearch-setup" --remove --keep
gone
[ -d "$data" ] || fault "the index was deleted without a yes"
"$setup" --user-rights --delete-index
installed user-rights
"$setup" --remove --all
gone
[ ! -e "$data" ] || fault "the index is still there"
[ "$(ls "$own")" = my.key ] || fault "not only the user's own file is left"
rm -r "$own"
echo "all good"
