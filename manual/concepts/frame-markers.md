# What "missed", "frames missing" and "unreliable" mean

[日本語](frame-markers.ja.md) ・ **English**

While you step through frames, a mark sometimes appears next to "Frame 128 / 719" at the bottom left of the viewer.
Each one means you cannot be sure that frame was captured exactly as it is in the original video.
Click the frame number to see a list of where each problem is in that recording.

## missed

**Shiori could not identify the picture for this frame and shows the preceding picture.**

Frame stepping still stops at this position.
But the picture shown belongs to the previous frame, so **if a new drawing starts on this frame, you cannot see it on screen.**
If you are using "the picture does not change" to judge timing, do not judge on a missed frame.

Shiori omits the missed frame count for 60fps recordings ([About frame accuracy](frame-accuracy.md)).

## frames missing ("8 frames missing" and so on)

**Some frames from the original video are missing from the frame table.** You may see a picture during playback, but Shiori cannot tell which source frame it belongs to.
When the source timestamps show a regular frame duration, Shiori counts missing frames from the time between them.
When the gap length is known or estimated, `.` steps forward and `,` steps back one frame at a time through the gap. The picture from before the gap stays on screen. At 60fps, “picture not identified” appears both in gaps and on missed frames.
Where the number is unknown, `.` jumps over the gap.
The mark appears on the frame just before the gap.

"~8 frames missing" means the number of missing frames was estimated from the times before and after the gap.
If it is off by one, every frame number after it is off by one too, and nothing on screen tells you so.
"gap - frame count unknown" is a place where even the number of missing frames is unknown.

## unreliable (frame number in red)

**Stepping through frames cannot be trusted for this recording as a whole.** The frame number itself turns red.
It appears when too many frames are missing, or when the pictures have fallen out of step with the frames of the original video.
Once out of step, it stays out of step from that point to the end. Because you cannot tell which frame the picture belongs to, this is more serious than "missed".

## Where the marks appear

Besides next to the frame number at the bottom left of the viewer, "{count} frames missed" or "unreliable" also appears in the details panel.
Shiori first confirms that the recording or replay was saved.
A follow-up notice appears only if Shiori detects missed frames, frame misalignment, or many missing frames.
If accuracy is not guaranteed, you still get the save confirmation. Check the viewer for the accuracy status.

The notice right after recording may add "possible gap at the start".
That means Shiori could not wait long enough for the picture to settle when the recording started.
"the preparation message may appear at the start" means the **Getting ready to record** message may have been captured at the very beginning of the recording.

## How this affects the timesheet

Shiori cannot identify the pictures for missed or missing frames, so these positions are grayed out in the timesheet and you cannot enter anything there ([Timesheet](../using/timesheet.md)).
The timesheet cannot be opened for an unreliable recording.
