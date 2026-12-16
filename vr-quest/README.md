# music.nikgob · Quest 3

A WebGL 2 music room with a desktop preview, WebXR lounge and passthrough cockpit. The page, fonts, synthesized demo music, procedural covers and bilingual lyrics need no outside services. Use Node.js 22.14 or newer and a current browser.

## First listen

From `vr-quest/` run

```sh
node scripts/serve.mjs
```

Open [localhost:8443](http://localhost:8443/) and click the play button or press Space. The room starts in a paused demo so the browser can unlock audio on your first gesture. Click **RU** for English. **Connect → Enter demo mode** restarts the demo from any profile. No package install is needed.

| Action | Desktop | Quest |
| --- | --- | --- |
| Look around | Drag, A/D | Turn your head |
| Zoom | Wheel outside wings, W/S | Move closer |
| Select, scrub or adjust volume | Click or drag | Aim and hold trigger or pinch |
| Browse / scroll lyrics | Wheel on wing, arrows on glass | Thumbstick Y or arrows |
| Skip / rotate albums | Left or right key, wheel on album strip | Thumbstick X, aim at strip to rotate |
| Search | Magnifier, type and press Enter | Magnifier, RU/EN keyboard on glass |
| Recenter | R or crosshair | Squeeze grip |
| Cinema | Moon, then click anywhere to restore | Moon, then trigger or pinch |

Click a timed line to seek. Scrolling pauses automatic following until you select **Follow**. The album strip opens the album on the left. The library starts with up to 100 tracks from Liked Songs, another populated playlist or the host queue. Search queries the host across the library, up to 250 results per category. Browsing to the bottom loads additional pages. Headset playback queues local files from the currently loaded results.

## Connect a host

Enable the music.nikgob API on the PC, Pi or phone. For direct access, bind it to a reachable interface on your trusted LAN. Open **Connect**, enter the host origin (for example `http://192.168.1.20:47210`) and token, then **Test connection** and **Connect**. Omitted ports default to 47210. Set up before entering XR. Choose a saved profile to refill both fields. Saving is opt-in and stores the token as plaintext in this browser's localStorage. Use **Forget** to delete a selected profile. Use a dedicated, revocable Guest token.

- **Headset** is the default with `read` and `media`. Guest tokens with these rights work without player control. The Read preset in this checkout only grants `read`. It cannot authorize media. Check the actual rights in the test result.
- **Room** follows the host via SSE. It needs `read` and `player`, plus `volume` for the volume slider and `queue` for direct queue entry selection. A control-only token starts here. The routing pill changes which player is controlled. Switching to Room pauses the headset. Returning leaves the host speakers alone.
- JSON uses Bearer authorization. Only events and media use query tokens. Keep URLs and network logs private. Audio uses `/v1/media/tracks/{id}/audio`, player operations use `/v1/player/*`, and the clock follows named `state` events. Browser codec support and local file availability determine which tracks can stream. Room visuals use a synthetic 80 BPM pulse when tempo is unavailable.

If direct requests fail because of CORS, local-network policy or HTTPS mixed content, restart the server with a fixed upstream and use **the page's own origin including its port** in Connect.

```sh
node scripts/serve.mjs --bind 127.0.0.1 --upstream http://192.168.1.20:47210
```

For that example enter `http://localhost:8443`. The optional relay forwards a limited set of authenticated v1 routes to the configured host, streams SSE and byte ranges, sets private no-store headers and refuses redirects. External or missing covers use local artwork. The default bind is all IPv4 interfaces. Use loopback for USB and local tests, and trusted HTTPS for LAN access. HTTP upstream traffic remains visible on that link. Never expose the development server to the internet.

See [Horizon OS](HORIZON_OS.md) for Quest Browser, USB, TLS, bookmarks and the optional Android panel.

## Verification

```sh
node --test test/*.test.mjs
```

The tests cover geometry, clock and lyrics, permissions, playback, input and rendering math. A temporary loopback host checks the relay. The renderer reuses canvas textures across eyes, refreshes them on state changes or time buckets, and animates the lyric atlas, halo, dome and floor on the GPU. The browser selects the actual XR refresh rate. Check frame timing on the headset before relying on 90 or 120 Hz.
