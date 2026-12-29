# Timesheet

[日本語](timesheet.ja.md) ・ **English**

While stepping through a recorded clip, you can enter drawing numbers and build a timesheet.
The result can be copied in a form you can paste into Toei Digital Timesheet.

## Opening it

Open a clip in the viewer and press the timesheet button.
The sheet appears in the same place as the details panel, replacing it. It has the columns Sec, Frame, Cell and Note.

<!-- Screenshot: the timesheet open in the viewer -->

It can only be opened for recordings made from 24fps video (23.976fps when streamed) whose frame numbers match the original video.
A timesheet counts 24 frames per second, so in 30fps or 60fps video the frames of the original video do not correspond to the animation's frames.
It also cannot be opened for an "unreliable" recording ([What "missed", "frames missing" and "unreliable" mean](../concepts/frame-markers.md)) or for videos you imported yourself.

Use a continuous recording for a new timesheet. If Shiori recorded a pause or seek in the original video, you can still open a sheet with existing entries, but you cannot start a new one. You can pause the recording freely in the viewer.

## Entering

While the sheet is open, the keys follow Toei Digital Timesheet.

| Key | Action |
|---|---|
| `0`–`9` | Enter a drawing number |
| `Enter` | Confirm and move to the next frame. Without typing a number, an empty frame gets a serial number |
| `Backspace` | Delete |
| `↑` / `↓` | Step frames |
| `Home` / `End` | Go to the first / last frame in the same column |
| `←` / `→` | Move between cell columns (you can enter into any column from A to G) |
| `F1` / `F2` / `F3` | ○ (in-between) / ● (reverse sheet) / × (empty). The numeric keypad `/` `-` `*` also work |
| `Ctrl+Z` | Undo |
| `Ctrl+Y` / `Ctrl+Shift+Z` | Redo |

Moving to another cell with the arrow keys, `Home` or `End` confirms the number or symbol in the cell you leave. If you reach an edge and cannot move, you can keep typing. Press `Esc` before moving to cancel.

If you type during playback, the video stops and the entry goes into the frame whose picture you were seeing.
If it stops on a missed frame or inside a gap, nothing is entered. The note next to the frame number tells you which it is.
Pressing `Enter` without typing does not change a number you already entered. To switch it to a serial number, delete it with `Backspace`, then press `Enter`.

### Undo

`Ctrl+Z` undoes entries and deletions one at a time, and moves to the frame that changed.
If you press it before confirming with `Enter`, it only clears what you are typing. Numbers you already confirmed do not change.

You can undo only while that clip is open. Moving to another clip or closing the viewer clears the history.

Clicking another cell discards an unconfirmed entry.

## Grayed-out rows

Missed frames and missing frames are grayed out, and you cannot enter anything there. They have no picture, so anything you entered would be guessed from the frames around them.
You can still delete an existing entry on a missed frame with `Backspace`.
"{frames} frames missed" in the sheet's header is the number of missed frames.

Rows for missing frames are inserted based on an estimate of how many frames are missing. If the estimate is off by one, everything you enter below it points to the frame next to the one you meant.

## Editing a clip

Removing audio alone copies the entire timesheet. Trimming copies entries in the selected range. If a hold extends into the cut, the new sheet starts that column with the held number or symbol. Typed numbers stay the same. Automatic numbering starts over in each column.

An existing entry on the first frame takes priority. A hold does not carry over past an empty cell (×), a seek, a missed frame, a gap or an uncertain frame match.

Editing the copy leaves the original sheet unchanged. Shiori warns you if it cannot copy the entries, for example when it cannot confirm the frame correspondence.

## Copying

Press **Copy** to put the sheet on the clipboard in a form you can paste into Toei Digital Timesheet.
Hover over the button to see how many seconds and frames it covers. Choose the column and position to paste into yourself.

There is no export to `.xdts` files.
