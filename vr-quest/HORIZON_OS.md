# Quest 3 on Horizon OS

## USB and Quest Browser

1. Enable developer mode on the Quest, connect USB, allow debugging in the headset and verify the device with `adb devices`.
2. From `vr-quest/` run `node scripts/serve.mjs --bind 127.0.0.1`. For an HTTP music host, append `--upstream http://192.168.1.20:47210` with its real address.
3. In a second terminal run `adb reverse tcp:8443 tcp:8443`. Open **http://localhost:8443/** in Quest Browser. Loopback provides a secure context for WebXR. Repeat the reverse command after reconnecting USB.
4. Start the demo or pair the host in the flat browser panel. With the relay, use `http://localhost:8443` as the host. Tap **VR** for the lounge or **MR** for passthrough. Accept spatial and hand permissions when offered. Use the system exit control or tap the active view pill to leave XR. Start the other session from the browser panel.

## Wireless LAN

Use a certificate trusted on the headset whose subject alternative names include the LAN IP or hostname. A self-signed certificate can be supplied if the device trusts it. Keep keys outside the served assets. A certificate warning or plain HTTP over Wi-Fi can leave immersive modes unavailable.

```sh
node scripts/serve.mjs --tls --cert /path/to/cert.pem --key /path/to/key.pem --upstream http://192.168.1.20:47210
```

Open the printed HTTPS address on the same Wi-Fi and allow local-network access. Use that same HTTPS origin for the relay. Omit the upstream option when the music host already provides browser-compatible HTTPS and CORS. Bookmark the page or use the browser's install shortcut where available. The included manifest supports standalone launch. The LAN server must remain available when opening the bookmark.

## Headset checks

- Confirm both eyes align at rest and after grip recenter. Check that the real room stays clear outside the panels in MR.
- Check Touch Plus trigger holds, thumbsticks, haptics, and hand pinch release on both slider edges. Enable hand tracking in Horizon OS first.
- Check audio unlock, seek, track transitions, SSE recovery, and lyric sync after headset sleep. Test the actual host's codecs and rights.
- Profile sustained frame time and temperature. The app requests 120 Hz or 90 Hz if advertised. The budgets are 8.33 ms and 11.11 ms respectively. Browser version, power settings and scene load affect delivery.

## Optional Android 2D panel

The existing ARM64 APK can run separately as a resizable Android panel. With a matching build from [android/README.md](../android/README.md), run these commands from the repository root.

```sh
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n dev.nikgob.music/.MainActivity
```

You can also open the app from **Unknown Sources**. The current manifest requests portrait orientation. Verify focus, audio service permissions, storage and resizing on the installed OS version. A future Horizon-specific Gradle flavor could supply a landscape/resizable activity manifest and panel metadata, with a wider native layout and pointer focus handling. The WebXR room runs independently in Quest Browser.
