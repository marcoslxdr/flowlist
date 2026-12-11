#!/bin/sh
# Assemble the macOS app bundle from the release binary.
#
# Usage: scripts/package.sh [--dev]
#
# Without flags this writes dist/Flowlist.app plus the release zip and dmg.
# `--dev` writes "dist/Flowlist Dev.app" instead: a separate bundle identifier
# and name, so a working build never collides with the installed release in
# Spotlight, Launch Services or `open -a`.
#
# The bundle is self-contained: the GUI, CLI and MCP server are the same
# executable, so `Flowlist.app/Contents/MacOS/flowlist` can also be used from a
# shell (`flowlist.app/Contents/MacOS/flowlist list`).

set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

dev=0
case "${1:-}" in
--dev) dev=1 ;;
"") ;;
*)
	echo "usage: scripts/package.sh [--dev]" >&2
	exit 2
	;;
esac

if [ "$dev" -eq 1 ]; then
	app="dist/Flowlist Dev.app"
	bundle_id=dev.flowlist.Flowlist.dev
	bundle_name="Flowlist Dev"
else
	app=dist/Flowlist.app
	bundle_id=dev.flowlist.Flowlist
	bundle_name=Flowlist
fi

if [ ! -f assets/icons/Flowlist.icns ]; then
	scripts/make-icon.sh
fi

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
cargo build --release --locked

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

cp target/release/flowlist "$app/Contents/MacOS/flowlist"
cp assets/icons/Flowlist.icns "$app/Contents/Resources/Flowlist.icns"

cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleExecutable</key>
	<string>flowlist</string>
	<key>CFBundleIconFile</key>
	<string>Flowlist</string>
	<key>CFBundleIdentifier</key>
	<string>$bundle_id</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>$bundle_name</string>
	<key>CFBundleDisplayName</key>
	<string>$bundle_name</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$version</string>
	<key>CFBundleVersion</key>
	<string>1</string>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.productivity</string>
	<key>CFBundleDocumentTypes</key>
	<array>
		<dict>
			<key>CFBundleTypeName</key>
			<string>Email Message</string>
			<key>CFBundleTypeRole</key>
			<string>Viewer</string>
			<key>LSHandlerRank</key>
			<string>Alternate</string>
			<key>CFBundleTypeExtensions</key>
			<array>
				<string>eml</string>
			</array>
			<key>LSItemContentTypes</key>
			<array>
				<string>public.email-message</string>
				<string>com.apple.mail.email</string>
			</array>
		</dict>
	</array>
	<key>LSMinimumSystemVersion</key>
	<string>13.0</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSCalendarsUsageDescription</key>
	<string>Flowlist reads your Calendar events to show them in Forecast.</string>
	<key>NSCalendarsFullAccessUsageDescription</key>
	<string>Flowlist reads your Calendar events to show them in Forecast.</string>
	<key>NSHumanReadableCopyright</key>
	<string>MIT licensed</string>
</dict>
</plist>
PLIST

plutil -lint "$app/Contents/Info.plist" >/dev/null
# macOS only grants UserNotifications to a non-ad-hoc signature. Set
# FLOWLIST_SIGN_IDENTITY to an Apple Development or Developer ID identity to
# produce a build where Settings -> Workflow -> Reminders can actually ask for
# permission. Without it the app is ad-hoc signed and notifications are
# refused by the system.
if [ -n "${FLOWLIST_SIGN_IDENTITY:-}" ]; then
	if ! codesign --force --options runtime --sign "$FLOWLIST_SIGN_IDENTITY" "$app" >/dev/null; then
		echo "error: could not sign with $FLOWLIST_SIGN_IDENTITY" >&2
		exit 1
	fi
	echo "signed with: $FLOWLIST_SIGN_IDENTITY"
else
	# A stable designated requirement matters for macOS privacy databases.
	# A plain ad-hoc signature is tied to the CDHash, so every rebuild looks
	# like a new app and Calendar/Notifications ask again. Keep the identifier
	# stable across rebuilds instead.
	codesign --force --sign - \
		--identifier "$bundle_id" \
		-r="designated => identifier \"$bundle_id\"" \
		"$app" >/dev/null 2>&1 || {
		echo "warning: ad-hoc signing failed; the bundle still runs locally" >&2
	}
	echo "warning: ad-hoc signed; notifications need FLOWLIST_SIGN_IDENTITY" >&2
fi

echo "packaged $app ($version)"

if [ "$dev" -eq 1 ]; then
	echo "dev build: open \"$app\""
	exit 0
fi

# The in-app updater downloads a release zip and looks for Flowlist.app inside
# it, so keep the bundle at the archive root and publish this file as the
# release asset.
zip="dist/Flowlist-$version.zip"
rm -f "$zip"
ditto -c -k --sequesterRsrc --keepParent "$app" "$zip"
echo "release asset: $zip"

# A drag-to-Applications disk image for people who prefer not to unzip.
dmg="dist/Flowlist-$version.dmg"
rm -rf dist/dmg-root
mkdir -p dist/dmg-root
cp -R "$app" dist/dmg-root/Flowlist.app
ln -s /Applications dist/dmg-root/Applications
rm -f "$dmg"
dmg_ok=0
if hdiutil create -volname "Flowlist" -srcfolder dist/dmg-root -ov -format UDZO "$dmg" >/dev/null; then
	echo "release image: $dmg"
	dmg_ok=1
else
	echo "warning: could not create $dmg" >&2
fi
rm -rf dist/dmg-root
# A release without its DMG is a failed release, not a warning: the zip
# alone would silently ship through the in-app updater's asset pick.
if [ "$dmg_ok" != 1 ]; then
	echo "error: could not create $dmg" >&2
	exit 1
fi
echo "launch with: open $app"
