#!/bin/bash
# Makes the Linux package from target/stage in target/release-files: the
# installer beside the files it installs.
#   bash packaging/linux/packages.sh
set -euo pipefail
stage=target/stage/CenterSearch
out=target/release-files
name="centersearch-$(bash packaging/version.sh)-linux-x64"
work=target/packages
rm -rf "$work"
mkdir -p "$out" "$work/$name"
cp -r "$stage" "$work/$name/files"
cp target/stage/centersearch-setup "$work/$name/"
find "$work/$name" -type d -exec chmod 755 {} +
find "$work/$name" -type f -exec chmod 644 {} +
chmod 755 "$work/$name"/centersearch-setup "$work/$name"/files/centersearch-{service,access,tray} \
    "$work/$name"/files/preview/centersearch-preview
tar -czf "$out/$name.tar.gz" --owner=0 --group=0 -C "$work" "$name"
rm -rf "$work"
ls -l "$out"
