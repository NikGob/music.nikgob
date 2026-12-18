# music.nikgob for LG webOS TV

A 1920 × 1080 packaged web app for webOS 6.5 / Chromium 79+. The TV streams from one music.nikgob or nikgobd host. The app writes only the selected language and three connection profiles to localStorage. It has no music database, offline mode, service worker or media download path.

## Connect

1. Enable the host's local API. Its default port is 47210. Use a trusted LAN and restrict access to the intended devices. HTTP exposes the token to anyone able to observe that traffic.
2. Issue a dedicated token with **Guest** as the actor. Select **Full** for TV audio and album art, or **Control** for host audio without art. Full Guest tokens still lack library write rights. The TV rejects other actors, tokens carrying the library right, and read-only tokens.
3. Use the bridge below if the browser enforces CORS. Select Computer, Raspberry Pi or Phone on the TV. Press OK to edit the host and token using the system keyboard. Enter the bridge address or a CORS-enabled API address, select the audio destination and choose **Test and connect**. The first screen defaults to Russian. The globe switches languages.
4. The app reconnects to the last saved profile at startup. Choose **Cancel** or press Back to stay in setup. Saved profiles have a dot beside their names. Tokens are masked on screen and stored in plaintext on the TV. Use **Forget** to remove a profile and revoke its token on the host when retiring the TV. Changing the saved address clears its token field.

## Browser preview and LAN bridge

Use Node.js 20+ from this directory. No dependency installation is needed. With an API on the same PC, run in PowerShell

```powershell
$env:HOST_API = 'http://127.0.0.1:47210'
npm run preview
```

Open [the preview](http://127.0.0.1:8080/) and enter **127.0.0.1:8080** as the host in the app. The preview forwards only the routes used here to the fixed upstream, including Range requests and SSE. Without `HOST_API` it only serves the app files. Use the actual API URL for a phone or Pi.

For an installed TV app with an opaque file origin, bind the bridge to the PC's LAN IP and allow that origin explicitly. Replace the example IP with the PC's address. Keep the bridge running and enter **192.168.1.10:8080** on the TV.

```powershell
$env:HOST_API = 'http://127.0.0.1:47210'
$env:BIND = '192.168.1.10'
$env:TV_ORIGIN = 'null'
npm run preview
```

Use a firewall rule limited to the TV. The string `null` is shared by many opaque origins. It does not authenticate a device. If the TV sends a different Origin, set `TV_ORIGIN` to that exact value. The bridge never injects a token and sends `Cache-Control: no-store`. Keep credentials and complete media URLs out of logs. Stop the bridge with Ctrl+C.

### Host integration

For direct cross-origin connections, handle OPTIONS before bearer authentication. Allow the configured origin, GET, HEAD, POST, PUT, OPTIONS and the Authorization, Content-Type and Range headers. Send Access-Control-Allow-Origin and Vary: Origin on actual responses including errors and SSE. Keep ordinary route authentication in place. Set Cache-Control: private, no-store on media including 206 responses to preclude HTTP disk caching outside the app. The bridge already handles these concerns for proxied files.

| Feature | Wire contract |
| --- | --- |
| Setup | GET `/v1/token` checks `actor` and `rights`, then GET `/v1/state` checks connectivity. REST uses `Authorization: Bearer …`. |
| Catalog | GET `/v1/albums`, `/v1/artists` and `/v1/tracks` take offset and limit. Artists sort by name, albums and tracks by date added. TV audio adds `local_only=1`. The app pages the list from GET `/v1/playlists` locally. |
| Details | GET `/v1/playlists/{id}`, `/v1/albums/{id}`, `/v1/artists/{id}`, `/v1/tracks/{id}`. Playlist and artist detail take offset and limit. Album detail arrives in full. |
| Search | GET `/v1/search` requires nonempty q. Singular kind, offset and limit select a group and page. Limit is at most 50 and offset + limit at most 250. |
| Media | GET `/v1/media/tracks/{id}/audio?token=…` and `/v1/media/albums/{id}/cover?token=…`. Audio supports byte ranges. Covers can redirect to a service. There is no resize parameter. |
| Lyrics | GET `/v1/tracks/{id}/lyrics` provides word or line timings, plain text or an instrumental flag. A 404 is normal. |
| Host audio | POST `/v1/player/play` with kind, id and optional shuffle, plus pause, resume, toggle, next, previous and seek under the same prefix. Seek uses delta_ms. PUT `/v1/player/mode` sets repeat or shuffle. PUT `/v1/player/volume` requires the volume right. Commands return a state envelope. GET `/v1/queue` supplies prev, current and next. POST `/v1/queue/{entry}/play` selects a place. |
| Events | GET `/v1/events?token=…` emits named state events. Position advances locally using rate and the server timestamp difference. Reconnect backs off from 1 to 30 seconds. |

Query tokens are supported only for media and events. The app never posts likes, downloads, playlist edits or listening feedback. TV audio uses only GETs. Host audio uses the shared host player and can replace its queue. Start a new selection on the TV before resuming or skipping on a newly connected host. Selecting a queue item before that starts a fresh Guest selection. Guest playback is attributed by the host. The state payload has no queue actor field, so avoid simultaneous owner control of that player. For complete isolation from the host queue, use TV audio.

## Controls and playback

| Remote | Action |
| --- | --- |
| D-pad, OK | Move the focus ring and select. Up from the first row reaches tabs or filter. Down from the last row reaches page controls. |
| Channel / Page Up and Down | Change pages in the library or queue. |
| Space / Backspace in Search | Insert a space / delete a character. Backspace on an empty query goes back. |
| Back (461), Escape | Close the keyboard or queue, return to the last view or exit on webOS. |
| Red / Green / Yellow / Blue | Home / search / queue / settings |
| Play / Pause / Stop | Resume / pause / clear TV playback. Host Stop pauses because the API has no stop command. |
| Rewind / Fast Forward | Seek by 10 seconds |
| Volume / Mute | Adjust the selected audio destination when webOS forwards these keys. On-screen controls are available in Now Playing. |
| Up from Play / Pause | Focus the full-screen lyrics button. Use ↑ and ↓ on screen to page through plain text. Back restores the cover. |
| Dim | Dim Now Playing immediately. Auto-dim waits 180 seconds after the last input or synced line change during playback and stays off in full-screen lyrics. A direction key wakes the screen. |

Home previews albums, playlists, artists and tracks. Use the arrow beside the tabs to browse the full category. Catalog mix shuffles up to 48 local tracks for TV audio. For host audio it picks a random track from the first 48 and requests shuffle on the host. Album, artist and playlist details offer Play and Shuffle in both modes. To keep memory bounded the TV shuffles long collections in batches of 48.

Only six rows are rendered per page. Browsing loads one focused cover after navigation settles or up to five on Home. TV audio requires a local file on the host and a codec supported by the TV. The host serves the original audio. The player preloads one successor during the final 12 seconds and reuses that audio element at track end. The browser controls buffering and decoder startup, so sample-accurate gapless transitions depend on the device. OK retries a failed stream from Now Playing.

## Test, pack and install

```powershell
npm test
npm run pack
Get-FileHash .\dist\dev.nikgob.music.tv_1.0.0_all.ipk -Algorithm SHA256
```

Compare the hash with the adjacent `.ipk.sha256`. The Node packager builds a deterministic Debian ar with two gzip-compressed ustar members. Only the manifest, app files, icons and generated webOS package metadata enter the IPK. Builds at or above 200,000 bytes fail.

On an already rooted LG TV with [Homebrew Channel](https://github.com/webosbrew/webos-homebrew-channel#luna-service) installed and its service active, use its Luna install method.

1. Serve **only** the dist directory temporarily on the trusted LAN. For example, on a PC with Python run `python -m http.server 8081 --bind 192.168.1.10 --directory dist`. Restrict access to the TV.
2. In an authorized shell on the TV, substitute the PC's IP and the 64 hexadecimal digits from the checksum file in the command below.
3. Wait for `finished: true`, stop the temporary file server, then launch **music.nikgob** from Home. The separate API bridge may still be needed for playback.

```sh
luna-send-pub -i luna://org.webosbrew.hbchannel.service/install '{"ipkUrl":"http://192.168.1.10:8081/dev.nikgob.music.tv_1.0.0_all.ipk","ipkHash":"REPLACE_WITH_SHA256","subscribe":true}'
```
