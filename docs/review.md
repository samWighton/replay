# Review two camera angles on a laptop

Use `--review` to inspect an existing set of frame-aligned 50 Hz JPEG
sequences on the [SSH bridge](remote-desk.md). This mode is independent
of a running recorder. It neither reserves media nor edits a playout bus.

```sh
desk=target/debug/replay-desk
host=user@recorder
archive=/srv/review/practice-01
"$desk" --review "$host" "$archive" 510 wide backboard
```

Omit the three trailing arguments to start with the first frame and first
two angles. Add `--png > pair.png` to export the two pictures at their
original proxy resolution (requires matching dimensions).

* Click or drag on the timeline. Use **← / →** for one frame,
  **Shift + ← / →** for ten, and **↓ / ↑** for fifty. Click a named
  marker to jump to it. The range is clamped. Labels follow their frame
  positions. Where labels overlap, click the count to open a chronological
  list. Use **↑ / ↓** or **Home / End**, then **Enter** to seek, or
  **Esc** to close. Each entry targets its original frame even when
  several markers land on the same pixel.
* Click either picture or press **1** or **2** to see the camera views at
  that frame. Jog or scrub while the picker is open to move all cameras
  in sync. Click a picture or use its number to select that camera at
  the displayed tick. Escape cancels and restores the original pair
  and position. Choosing the
  opposite angle swaps the panels, as does **S**. Pictures and their tick labels update together.
  While a request is pending the desk keeps just the latest destination.
  Swapping the displayed pair is local. A window retains up to twelve
  recent complete pairs (24 MiB of decoded pixels maximum) for reverse
  jogging within the immutable archive. Missing images are not cached.
  **Reload** retries the requested pair. Missing images have their own
  placeholder; a connection failure leaves the previous pair labelled.
* **M** marks the displayed instant across cameras, even when another
  request is pending. **Shift + M** returns to the last mark; **[** and
  **]** jump between local marks and archive markers. Local marks are
  amber ticks on the timeline. The window keeps the last 64 distinct
  marks; these are bookmarks, not reservations on server media.
* **Set Cut** (`C`) uses the displayed left angle **before** the chosen
  tick and the right angle **from** that tick. **Set In** (`I`) and
  **Set Out** (`O`) trim the range, including the Out frame. Set the cut
  first if the new In would pass the current cut. The two shots must
  each contain at least one frame. Use Shift with I, C or O to recall
  both angles and that position.
* **Z** undoes a cut change and **Shift + Z** redoes it. Ctrl or Command
  with those keys also works. The pair view remembers up to 64 changes
  to In, Cut, Out and pasted decisions, including the saved camera order.
  Undo leaves the playhead, displayed cameras and bookmarks where they
  are. Use **Shift + C** to see the restored cut in both saved angles.
* **Check cut** (`V`) shows the In, last outgoing, first incoming and
  Out pictures in one sheet. It uses the cameras saved by **Set Cut**
  even if you have since changed views. Click a picture or press **1–4**
  to open that boundary with both cameras. **Esc** or **V** goes back
  without moving the playhead. Missing pictures are labelled. This
  checks the four boundaries only, not every frame between them.
* **Copy cut** copies a short code. Save it as text or send it to another
  operator using the same archive. **Paste cut** validates the archive
  ID, named angles and range before restoring it. Unsaved changes are
  local to this window.

```sh
code=DMF1:practice-01-a:480:530:590:wide:right
"$desk" --review "$host" "$archive" --cut "$code"
"$desk" --review "$host" "$archive" --cut "$code" --png > cut.png
"$desk" --review "$host" "$archive" --angles 510 --png > cameras.png
```

The storyboard shows the first and last frames of each shot: wide 480
and 529 on top, right 530 and 590 below. It samples the boundaries only.
It does not certify that intervening pictures are available.
The camera sheet follows manifest order with up to four pictures per row.
The picker requests up to four pairs in one batch on the review channel.

## Archive layout

Use an immutable directory containing `review.json` and regular files
named `ANGLE-TICK.jpg`, such as `wide-510.jpg`. Supply a unique `id` for
each revision. Relative ticks must already be synchronised across cameras.
The bridge does not infer synchronisation from filenames or timestamps.
To publish a replacement, prepare a new directory with a new ID and
switch the archive path to it. Keep the old files intact for existing
reviewers: each open bridge reads relative to its original directory.
After a disconnect, a request for the previous ID fails rather than
showing the new match at an old frame number. Reopen the desk to load
the replacement.

```json
{
  "id": "practice-01-a",
  "title": "Basketball practice 01",
  "first": 450,
  "end": 591,
  "angles": ["wide", "backboard", "right"],
  "markers": [[510, "Release"], [590, "At the rim"]]
}
```

`first` is inclusive and `end` exclusive. Use 2–8 distinct angle names,
up to 16 optional markers, and ASCII letters, digits, `_` or `-` for the
ID and angle names (1–64 bytes). Labels are 1–120 bytes. Use 16:9 JPEGs
up to 1920×1080 and 256 KiB per file. Manifest limit: 8192 bytes.

`replay bridge DIRECTORY review` accepts `manifest` and
`pair ID TICK LEFT_INDEX RIGHT_INDEX` lines on one persistent connection.
Indices are zero-based. Within the usual `RPL1` framing, the first field
is the manifest or the requested `{tick,angles}` selection. The remaining
two fields are the ordered JPEGs, empty for a manifest or missing angle.
