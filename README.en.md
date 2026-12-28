# Shiori

[日本語](README.md) ・ **English**

A Windows desktop app that lets you keep a moment from the anime you are streaming as an image or a video clip with a single key,
and look back at it later frame by frame, one frame of the original video at a time.

**Core idea: "the moment you catch the frame you wanted, it's already filed away."**

The title, playback position and URL are recorded the moment you capture, so there is nothing to sort out afterwards.

<!-- Screenshot: the library, and stepping through frames in the viewer -->

## Getting started

Shiori works as two parts: a desktop app and a browser extension.

1. Download the latest installer (`Shiori-Setup-x.x.x.exe`) from [GitHub Releases](https://github.com/salty032/shiori/releases) and run it.
2. Load the browser extension that comes with the app into your browser (Chromium-based browsers and Firefox 142 or later).
3. Turn off hardware acceleration in your browser. If it stays on, your captures come out black.

When you open the app, **Set up Shiori** walks you through steps 2 and 3.
Detailed steps are in [Installation](manual/getting-started/installation.md).

## What it does

- **Capture and record with one key**: `Alt+S` keeps an image, `Alt+D` records a clip of up to 30 seconds. The player's controls are hidden at the moment of capture, so only the picture is kept.
- **Frame stepping**: Use `,` / `.` to step through source frames when the recording has a source frame table. Shiori flags detected misses and gaps, or tells you when it cannot confirm the match between pictures and source frames. [About frame accuracy](manual/concepts/frame-accuracy.md)
- **Timesheet**: enter drawing numbers while stepping through frames, and copy the result in a form you can paste into Toei Digital Timesheet.
- **Find and organize**: filter by title, notes, tags, date and site. AI auto tagging (WD Tagger) is available too.
- **Everything stays on your PC**: what you capture and its records are stored only on your PC and never sent anywhere.

## Manual

- [Shiori Manual](manual/index.md)
- [Tutorial: capture one image, record one clip, step through it](manual/getting-started/tutorial.md)
- [Troubleshooting](manual/troubleshooting.md)

---

## Disclaimer

Shiori is a tool for organizing and looking back at video you are entitled to watch, on your own PC.
It has no feature that sends what you capture anywhere. Check the terms of each streaming service and the applicable laws, and use it within the scope of private use.
The author accepts no liability for any damages arising from its use.

---

## License

Released under the [MIT License](LICENSE). Anyone may use, modify and redistribute it, as long as the copyright notice and license text are kept.
Licenses of the other software bundled with Shiori are in [NOTICE.md](NOTICE.md).

## Development

See [Development setup](manual/development/setup.md) for setting up a development environment.
