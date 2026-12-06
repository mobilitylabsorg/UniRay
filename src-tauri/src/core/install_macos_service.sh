# Embedded in the signed app. Invoked once as root to install or replace the service.
set -eu
app=$1
hash=$2
uid=$3
support=$4
label=$5
plist="/Library/LaunchDaemons/$label.plist"
job="system/$label"

case "$hash" in *[!0-9a-f]*|'') exit 2 ;; esac
test "${#hash}" -eq 40
case "$uid" in *[!0-9]*|''|0) exit 2 ;; esac
test ! -L "$support"
if test ! -e "$support"; then
    /usr/bin/install -d -o root -g wheel -m 755 "$support"
fi
test "$(/usr/bin/stat -f '%u:%p' "$support")" = '0:40755'

stage=$(/usr/bin/mktemp -d "$support/.install.XXXXXXXX")
trap '/bin/rm -rf -- "$stage"' EXIT
candidate="$stage/UniRay Alpha.app"
installed="$support/app-$hash"
staged_hash() {
    /usr/bin/codesign -d --verbose=4 "$1" 2>&1 | /usr/bin/sed -n 's/^CDHash=//p'
}

if test ! -e "$installed"; then
    /usr/bin/ditto "$app" "$candidate"
    test -z "$(/usr/bin/find "$candidate" -type l -print -quit)"
    /usr/sbin/chown -R root:wheel "$candidate"
    /bin/chmod -R go-w "$candidate"
    /usr/bin/codesign --verify --deep --strict "$candidate"
    test "$(staged_hash "$candidate")" = "$hash"
    /bin/mv "$candidate" "$installed"
else
    test ! -L "$installed"
    test "$(/usr/bin/stat -f '%u' "$installed")" = 0
    /usr/bin/codesign --verify --deep --strict "$installed"
    test "$(staged_hash "$installed")" = "$hash"
fi

/bin/cat > "$stage/service.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>$label</string>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><true/>
<key>ProgramArguments</key><array>
<string>$installed/Contents/MacOS/uniray-helper</string>
<string>--service</string><string>$uid</string><string>$hash</string>
</array>
</dict></plist>
PLIST
/usr/bin/plutil -lint "$stage/service.plist"
if test -f "$plist"; then
    /bin/cp -p "$plist" "$stage/previous.plist"
fi
if /bin/launchctl print "$job" >/dev/null 2>&1; then
    /bin/launchctl bootout "$job"
fi
if /usr/bin/install -o root -g wheel -m 644 "$stage/service.plist" "$plist" &&
    /bin/launchctl bootstrap system "$plist"; then
    exit 0
fi

/bin/launchctl bootout "$job" >/dev/null 2>&1 || true
if test -f "$stage/previous.plist"; then
    /bin/cp -p "$stage/previous.plist" "$plist"
    /bin/launchctl bootstrap system "$plist"
else
    /bin/rm -f "$plist"
fi
exit 1
