# Multi-sampled instruments (SFZ)

WaveCraft's built-in **Sampler** can play a multi-sampled instrument: many recordings, each
mapped to a range of keys and velocities, as sample libraries ship them. Load one from an
[SFZ](https://sfzformat.com/) file:

```sh
soundcraft-cli song.scraft mix.sampler_load_sfz '{"track": "Piano", "path": "/libs/piano/piano.sfz"}'
```

In the app, open an instrument track's Sampler window and press **Load Instrument…**, or drop an
`.sfz` file on the window.

Params: `track` (default: the selected instrument track), `path` (the `.sfz` file) and optional
`params` (Sampler parameters that override the instrument's own). The reply lists `zones`,
`recordings`, `frames`, `channels`, `skipped` (regions left out, counted by reason) and `partial`
(true when some regions were left out). The command is undoable, and it reads only inside the
automation read roots, the `.sfz` file and every recording it names alike.

## What is read

Headers `<control>`, `<global>`, `<master>`, `<group>` and `<region>`, with inheritance; `#define`
and `#include`. Opcodes:

| Opcode | Meaning |
| --- | --- |
| `sample`, `default_path` | the recording (any format `mix.sampler_load` reads; `\` is read as `/`) |
| `key`, `lokey`, `hikey`, `pitch_keycenter`, `octave_offset`, `note_offset` | key range and root (numbers or note names) |
| `lovel`, `hivel` | velocity range; overlapping regions sound together (layers) |
| `tune`, `transpose` | fine and coarse tuning |
| `volume`, `amplitude` | gain |
| `offset`, `end` | the part of the recording to play |
| `loop_mode`, `loop_start`, `loop_end` | sustain loops (`loop_continuous`, `loop_sustain`) and `one_shot` |
| `ampeg_attack`, `ampeg_decay`, `ampeg_sustain`, `ampeg_release` | the Sampler's envelope (from the first region) |

Left out, and counted in `skipped`: generator regions (`sample=*…`), release triggers, round robins
after the first, keyswitched regions other than the default, and empty ranges.

## How it is stored

The recordings are decoded once, converted to the session rate and joined into one source in the
session's pool, so a saved session (and a `.scraftz` bundle) plays without the library. The key map
is the Sampler's state (`Insert.state`), a small text format:

```
wavecraft-zones 1
<start> <end> <root> <key_low> <key_high> <vel_low> <vel_high> <gain_db> <tune_cents> <loop_start|-> <loop_end|-> <flags|->
```

Frames are positions in the joined source; the flag `o` marks a one-shot zone. A damaged map is
refused as a whole and the Sampler plays its single sample as before. Loading a single sample with
`mix.sampler_load`, or clearing it, removes the map.

## Releases

`.github/workflows/release.yml` builds WaveCraft with the repository's packaging scripts, without
code signing. A push to `release-test/<name>` builds every platform and checks that the CLI has
`mix.sampler_load_sfz`. A push to `release` also publishes `v<version>`, using the same file names
as SoundCraft's releases, so tools that install SoundCraft can install WaveCraft instead. If
`v<version>` already exists, the run publishes nothing: bump the version first.
