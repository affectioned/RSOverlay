# Brand

| File | What |
| --- | --- |
| `rsoverlay-logo.svg` | The logo tile: two solid windows, the one behind dimmed, in the style of SteamVR's own icons (our own drawing), rose on the dark tile all the rsvr-apps share. |
| `rsoverlay-logo-1024.png` | The tile at 1024 px (store art, website). |
| `rsoverlay-discord-1024.png` | The same logo as a full dark square without the tile's rounded corners and edge (Discord rounds it itself): the Discord art asset `rsoverlay-mark`. |
| `rsvr-apps-logo.svg` | The [rsvr-apps](https://github.com/rsvr-apps) organization's logo: a VR headset standing in its playspace ring, solid shapes in the same style. |
| `rsvr-apps-logo-1024.png`, `-256.png` | It at 1024 px (uploaded as the org avatar; the website copies it) and 256 px. |
| `crates/rsoverlay-ui/src/icons/brand.svg` | RSOverlay's mark in white for the app (tinted at runtime), next to the wordmark. |

`python tools/make-icon.py` writes RSOverlay's tile, the SteamVR icon and
the white mark (then `tools/make-headset-icon.py` for the Steam Frame
build's icon); `python tools/render-org-logo.py` writes the org logo files.
RSPlayspace, RSFaceTracking and RSVR Setup keep their own logos in their
`docs/brand`.

**Discord:** the presence shows the art asset uploaded to RSOverlay's
Discord application (`1575260540941635705`), not a file in this repo. After
changing the logo, make the square version again and upload it in the
Discord Developer Portal › the app › Rich Presence › Art Assets, under the
same key `rsoverlay-mark` (delete the old one first). Discord can take a
while to show a new asset.
