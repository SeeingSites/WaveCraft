# Convert to MIDI

Convert to MIDI turns audio clips into MIDI clips you can edit and play with any instrument. Each
converted track gets a new instrument track right under it. The track holds a MIDI clip at the same
time and length as each audio clip, with an instrument already loaded. One Undo removes all of it.

## In the app

Select one or more audio clips, then either:

- choose **Clip › Convert to MIDI**, or
- right-click an audio clip in the Edit window and choose **Convert to MIDI…**.

The dialog asks for:

| Choice | What it does |
|---|---|
| **Part** | **Melody** and **Bass** find one note at a time (Bass listens lower, down to about 30 Hz). **Drums** finds kick, snare and closed hi-hat hits and writes them as notes 36, 38 and 42. **Automatic** picks the part from the track's name (drum, kick, snare, hat, perc, beat or kit → Drums; bass → Bass), and otherwise from the sound itself. |
| **Quantize** | Off, or moves each note's start to the nearest 1/4, 1/8, 1/16 or 1/32 of the session's grid. |
| **Sampled instrument** | Empty uses the built-in Drum Synth for drums and the Subtractive Synth for everything else. Choose an `.sfz` file to load a multi-sampled instrument instead (see [multisample.md](multisample.md)). |
| **Mute the audio clips** | Mutes the converted audio clips, so you hear only the new MIDI. |

Louder notes get higher velocities. Audio with no notes found is refused, and nothing changes.

## From the command line and agents

The same feature is the command `clip.convert_to_midi`:

```sh
soundcraft-cli song.scraft clip.convert_to_midi '{"clips": [12], "part": "drums", "quantize": 16}'
soundcraft-cli song.scraft clip.convert_to_midi '{"part": "bass", "instrument": "/libs/bass/instrument.sfz", "mute_source": true}'
```

| Parameter | Default | |
|---|---|---|
| `clips` | the selected clips | Audio clip ids. Clips that are not audio are skipped. |
| `part` | `auto` | `auto`, `melody`, `bass` or `drums`. |
| `quantize` | `0` | `0` (off), `4`, `8`, `16` or `32`. |
| `instrument` | by part | A built-in instrument id (`subtractive_synth` or `drum_synth`) or a path to an `.sfz` file. Through MCP the path must be inside an `--automation-read-root`. |
| `mute_source` | `false` | Mute the converted audio clips. |

It returns `{"tracks": [{"source", "track", "part", "clips", "notes"}]}`: one row per new
instrument track, with its source track, the part used, the new MIDI clip ids and the number of
notes.

## What it can and cannot hear

- Melody and Bass find **one note at a time**. On chords they follow the strongest note, or none.
  Chord detection is planned.
- Drums finds three kinds of hit by frequency band. Toms, cymbals and percussion either land on the
  nearest of the three or are missed.
- A full mix is several parts at once. Split it into parts first (for example with
  [suno2daw](https://github.com/SeeingSites/suno2daw), which separates songs into stems), then
  convert each part.
- **Edit › Copy Special › Audio as MIDI** still copies the notes of a selection to the clipboard
  instead of making a track.
