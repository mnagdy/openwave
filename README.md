<p align="center">
  <img src="docs/images/openwave-icon.png" width="112" height="112" alt="OpenWave app icon">
</p>

<h1 align="center">OpenWave</h1>

<p align="center"><strong>Shape your sound.</strong><br>
Open-source room measurement and filter design for macOS.</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#first-session">First session</a> ·
  <a href="#nad-m10">NAD M10</a> ·
  <a href="#command-line">CLI</a> ·
  <a href="#documentation">Documentation</a>
</p>

Measure how your room affects each speaker, or start with a saved Dirac Live project. Compare the measured response with a target curve, fine-tune the bass and treble, and export a target for Dirac Live or a filter for each speaker.

<p align="center">
  <img src="docs/images/curve-presets.png" width="720" alt="OpenWave showing five presets above a graph of the left and right speaker responses and the Balanced target in blue">
</p>

> [!NOTE]
> **Experimental software.** You can try the demo, edit curves and export files without playing audio. Speaker measurements and direct NAD M10 correction still need [acoustic validation](#current-status).

## Quick start

You'll need macOS 12 or later, the Xcode Command Line Tools and a Rust toolchain compatible with `Cargo.lock`. The minimum declared Rust version is 1.88. The [recorded build](docs/validation.md) used Rust 1.99 on Apple Silicon.

```sh
git clone https://github.com/mnagdy/openwave.git
cd openwave
cargo run --release --locked -- demo
```

The demo opens **Shape sound** with a simulated room. Select **More bass** to preview the change in amber. Choose **Use More bass** to apply it, then **Undo last preset** to return to the original curve.

Run `cargo run --release --locked` to start a new session. No Dirac software or amplifier is required for local filter design.

<details>
<summary><strong>Build the macOS app or connect to a player</strong></summary>

```sh
sh scripts/build-macos.sh
open dist/OpenWave.app
```

The script signs the bundle locally with an ad hoc signature. The app is neither Developer ID signed nor notarized.

To open the desktop app with a specific player, substitute its IP address below.

```sh
cargo run --release --locked -- --device 192.168.1.20
```

Allow local network access to connect to a player. Microphone access is only needed for recording.

</details>

## First session

1. **Set up.** Choose **Import measurements…** to open a Dirac Live `.liveproject`, or select a microphone to [take new measurements](#take-new-measurements).
2. **Measure.** Review the saved takes and exclude any you don’t want in the average. OpenWave normalizes levels over 500–2,000 Hz and calculates a power average for each speaker.
3. **Shape sound.** Use the legend to show or hide each speaker. Choose a preset or edit points on the graph. Start with **Bass only** (30–500 Hz) or select **Full range** to include treble adjustments. Set the maximum boost. Both speakers share the target. OpenWave designs each filter from that speaker’s own average.
4. **Export.** Save your session as `.openroom.json`, then choose the output that matches your playback system.

| Destination | What to export | Next step |
| --- | --- | --- |
| Dirac Live | **Export target curve** (`.txt` or `.targetcurve`) | Load the target for each speaker group in licensed Dirac Live. Calculate and transfer the filters there. |
| Software convolver | **Calculate both filters** → **Save FIR WAV** | Save each speaker’s WAV separately, then load both in your convolver. |
| [NAD M10](#nad-m10) | **Prepare stereo amplifier filter** | Review the experimental stereo preview. Sending requires separate confirmation. |

Each linear-phase finite impulse response (FIR) filter has 4,097 taps and adds about 42.7 ms of delay at 48 kHz. OpenWave reserves headroom for boosts. Use an external convolver for playback. Direct M10 transfer uses a separate format.

<details>
<summary><strong>Dirac Live import and calibration</strong></summary>

OpenWave reads named response graphs and leaves the original project untouched. The importer was checked against five [version 10 projects](docs/project-format.md). Other format versions may differ. Proprietary filters and unidentified target settings are excluded.

Imported curves retain their existing processing. Microphone calibration applies only to raw captures and WAV recordings. Assign known microphone positions manually when importing older measurements.

</details>

## Take new measurements

Use a measurement microphone with its matching calibration file. The [13-position guide](docs/interface.md#measurement-guide) starts at ear height in your main seat, then shows where to move the microphone around the listening area.

**Start at low amplifier volume.** A sweep’s digital level doesn’t tell you how loud it will be in the room. Disable existing correction and tone controls before measuring.

- **Mac output** — Connect the Mac’s stereo output to the amplifier and select the matching input. Check the left and right channels (1 and 2 by default). A BluOS connection alone doesn’t route Mac audio to the M10.
- **WAV files** — Choose **Recorded speaker** and pair the recording with its original reference sweep. Both files must match the session sample rate.
- **M10 network** — This experimental route uses the player’s sweep and a Mac microphone. Playback, stopping and restoration of player settings have only been tested in simulation. Review each network capture before including it.

Green positions have both speakers included. Amber marks takes awaiting review and purple marks a missing side. A blue ring marks the selected position. Retakes preserve earlier responses.

For live capture, choose **Measure point** and keep the microphone still through both sweeps, left then right. The guide advances when both responses are saved. Stopping preserves completed takes. See [audio measurement](docs/audio.md) for routing, timing and clock drift limitations.

## NAD M10

For the Dirac Live workflow, export a target curve from OpenWave and use licensed Dirac Live to calculate and transfer the filter. OpenWave’s own filter designer does not implement Dirac’s mixed-phase optimizer, Bass Control or ART.

### Experimental native transfer

1. In **Set up**, connect to the M10 and choose **Read amplifier capabilities**.
2. In **Shape sound**, choose **Bass only** or **Full range**. The native boost limit is 6 dB.
3. In **Export → Direct M10 transfer**, enter a filter name and choose **Prepare stereo amplifier filter**. Review both speakers, the correction range and the shared attenuation. Preparing the preview leaves the player unchanged.

> [!WARNING]
> Sending a filter may activate correction. Failure or cancellation can leave a partially written slot. OpenWave cannot roll back a transfer and does not retry automatically.

**Send experimental filter to M10** requires a separate acknowledgement. OpenWave checks that the selected candidate (index 0, 1 or 2) is still empty. How those indexes map to the player’s visible slots remains unverified.

<details>
<summary><strong>Playback level and frequency limits</strong></summary>

**Full correction** is the default. To preserve more playback level, try **Level priority** with a 6 dB limit on shared attenuation. A smaller limit can reduce the depth of the EQ. An 8 dB limit allows more correction. The preview shows the trade-off. This setting only affects direct transfers.

At a session rate of 48 kHz, **Full range** selects 30 Hz to 20 kHz. Custom limits can start at 20 Hz. The capture limit is the lower of 20 kHz and 45% of the sample rate. OpenWave prepares three variants together. The 32 kHz filter tapers to unity by 15,680 Hz. The 44.1 and 48 kHz filters can reach 20 kHz when the measurements and selected limits allow it.

OpenWave smooths the measured midrange and treble over one-sixth of an octave, leaving target points unchanged. The preview reports filter approximation error separately from the predicted difference between the corrected room response and the target.

</details>

<details>
<summary><strong>Name or remove a saved filter</strong></summary>

**Filter name** accepts up to 80 UTF-8 bytes after trimming outer whitespace. Clearing it restores **OpenWave — Stereo** or **OpenWave — Level**. Save the session to keep the name. Changing it clears the preview and confirmation. Duplicate names trigger a warning and still require an empty slot. The CLI option `native-package --name` overrides the name for one preview.

To view saved filters, read amplifier capabilities in **Set up** or choose **Export → Manage Dirac filters…**. To remove the active filter, first switch filters or turn Dirac off in BluOS, then refresh capabilities.

**Removal is permanent on the player.** Choose **Remove…** beside an inactive filter, verify the player, name and index, then choose **Remove filter** or **Cancel**. Local projects stay on your Mac. Avoid simultaneous edits in other apps. If verification fails, refresh and check the player before continuing.

</details>

### Current status

Desktop editing, session save and load, target export and local FIR design have been tested. Hardware checks include microphone capture, M10 capabilities and filter listing. One M10 acknowledged a stereo transfer and OpenWave verified the slot identity. The owner reported quieter playback than with Dirac Live. The applied response and playback level still need measurement.

All 117 library tests and 24 desktop tests passed for macOS build 8. Network sweeps and filter removal have only been tested with simulated players.

## Command line

The desktop app and CLI share the `open-room` executable. After the release build, run the following commands from the repository root. Replace `room.liveproject` with your project path. Channel indexes start at zero.

```sh
target/release/open-room inspect-project room.liveproject
target/release/open-room import-project room.liveproject room.openroom.json
target/release/open-room export-target room.openroom.json target.txt
target/release/open-room filter room.openroom.json left-fir.wav --channel 0
```

<details>
<summary><strong>Audio devices, recordings and sweep analysis</strong></summary>

```sh
target/release/open-room audio-devices
target/release/open-room record "Microphone name" capture.wav --channel 0 --seconds 10
target/release/open-room extract-recordings room.liveproject new-recordings-directory
```

`record` captures microphone input without playback. `extract-recordings` saves the original Ogg files to a new directory.

```sh
target/release/open-room sweep reference.wav --rate 48000 --seconds 8
```

Play the generated WAV through the system you want to measure and record the full sweep and its decay at the same sample rate. Use that recording for analysis.

```sh
target/release/open-room analyze reference.wav recorded-sweep.wav response.json
```

</details>

<details>
<summary><strong>Player discovery and read-only M10 commands</strong></summary>

Replace the example IP with your player’s address. These commands read metadata and can save local files. They leave playback and filter slots unchanged.

```sh
target/release/open-room discover
target/release/open-room probe 192.168.1.20
target/release/open-room native-info 192.168.1.20
target/release/open-room native-reference 192.168.1.20 native-reference.wav
target/release/open-room native-package 192.168.1.20 room.openroom.json filter-preview.json --slot 1 --name "Evening stereo"
```

</details>

## Documentation

The guides below cover earlier builds. For build 8 filter controls and validation, see [NAD M10](#nad-m10) and [Current status](#current-status).

| Topic | Guides |
| --- | --- |
| Desktop workflow | [Interface and presets](docs/interface.md) · [Audio measurement](docs/audio.md) · [Project import](docs/project-format.md) |
| Filter design | [DSP and limitations](docs/DSP.md) · [Native transfer](docs/native-transfer.md) · [Validation record](docs/validation.md) |
| NAD and BluOS | [Public interfaces](docs/protocol-research.md) · [Device protocol](docs/device-protocol.md) · [Investigation checklist](docs/investigation.md) |

## Contributing

Reproducible format examples, numerical tests and documented hardware checks are welcome. Use synthetic fixtures and keep private sessions, recordings, identifying device data and proprietary files out of contributions.

```sh
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
```

## License

OpenWave’s original source is available under the [MIT License](LICENSE). See [third-party notices](THIRD_PARTY_LICENSES.txt) for dependency licenses.

OpenWave is independent of Dirac, NAD and BluOS. Their names identify compatible formats or devices. Trademarks belong to their respective owners.
