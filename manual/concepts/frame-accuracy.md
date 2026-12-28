# About frame accuracy

[日本語](frame-accuracy.ja.md) ・ **English**

Use `,` / `.` in the viewer to step through source frames when the recording has a source frame table. At a fixed frame rate, each frame lasts 1/fps seconds. A drawing held for two frames still counts as two frames.

## Recordings at 24, 29.97 or 30fps

A frame lasts about 41.7ms at 24fps or 33.3ms at 30fps. A temporary delay in screen capture can cause Shiori to miss a picture even at these rates.

Pause playback and click the frame number in the lower left to check the recording.

- **Accuracy not guaranteed** — click for the reason. If Shiori could not confirm the match between pictures and source frames, a drawing change may appear at the wrong frame even when the timesheet is available.
- **File frame** — each step advances one frame of the recording file. Without a source frame table, counting these steps cannot establish how many source frames a drawing lasted.
- If the frame position is unknown, Shiori estimates the step duration from the frame rate.

## Recordings at 59.94 or 60fps

You can record these videos, but frame accuracy is not guaranteed. At 60fps each source frame lasts about 16.7ms. Shiori omits counts of missed frames and gaps.

[What missed frames, gaps and unreliable recordings mean](frame-markers.md)
