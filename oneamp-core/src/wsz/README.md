# Classic skins

`WszLoader` reads a `.wsz` (Winamp 2 and 5) into a `WszSkin`: the sheets of
sprites as RGBA, the shape of the windows, the colours of the playlist and of
the visualizer, the cursors, and a font when there is one. `modern` skins
(`.wal`) are another format.

```rust
use oneamp_core::wsz::{SkinComponent, WszLoader};

let skin = WszLoader::load_from_file("skin.wsz")?;
let buttons = skin.get_bitmap(SkinComponent::CButtons);
```

- The archive needs a `main.bmp`; without it, it is no skin.
- Names are read in any case and in any folder: many skins are zipped with
  theirs.
- What a skin lacks, or has in a form that can't be read, is that of Winamp's
  own (`WszSkin::base()`), sheet by sheet. A skin without `balance.bmp` shows
  its volume there.
- Magenta (255, 0, 255) is transparent everywhere, and the commonest colour of
  `text.bmp`: the ground of its letters.
- `region.txt` cuts the corners of the windows out of their sheets.

| File | Holds |
|---|---|
| `main.bmp` | the player, 275×116 |
| `titlebar.bmp` | its title bars, those of the mini mode, and their buttons |
| `cbuttons.bmp` | previous, play, pause, stop, next, eject; pressed below |
| `numbers.bmp`, `nums_ex.bmp` | the figures of the time; the second has a minus sign |
| `playpaus.bmp`, `monoster.bmp` | the lights |
| `text.bmp` | the letters of the title display |
| `posbar.bmp`, `volume.bmp`, `balance.bmp` | the sliders |
| `shufrep.bmp` | shuffle, repeat, and the buttons of the other windows |
| `eqmain.bmp`, `eqmain_iso.bmp` | the equalizer; the second for the bands of ISO |
| `pledit.bmp`, `pledit.txt` | the frame of the playlist, and its colours |
| `viscolor.txt` | the colours of the visualizer |
| `region.txt` | the shape of the windows |
| `*.cur`, `*.ani` | the cursors |

There are thousands of them at <https://skins.webamp.org/>.
