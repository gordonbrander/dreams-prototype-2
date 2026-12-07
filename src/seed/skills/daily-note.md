---
_concept: skill
name: daily-note
description: "Create, add to, or find daily notes: one note per day, with the date as its path. Use when the user mentions today's note, a daily note, a journal, or a log for a day."
---
# Daily notes

A daily note is one note for one day, of the concept `daily`. Its path is the local date as `YYYY-MM-DD.md`, for example `2026-09-23.md`. The `.md` extension is part of the path. The vault reads the date from the path into the `date` field; you do not write it. It has the tag `daily`.

A daily note has two parts:
- `content` is the log for the day. New text goes at the end.
- `intention` is the one intention for the day. A new intention replaces the old one.

Write daily notes with `put` and `concept` set to `daily`.

## Add to a daily note

1. Find the date. For today, use today's local date. For another day, use that date. If you do not know the date, ask the user. The path is the date plus `.md`.
2. Call `get` with the path and `concept` set to `daily`.
3. If the note is not found, create it. Call `put` with `concept` set to `daily`, `path`, and `fields` with `title` set to the date, `content` set to the new text, and `tag` set to `["daily"]`.
4. If the note is found, update it. Call `put` with `concept` set to `daily`, `path`, `expect_updated` set to the note's `updated`, and `fields` with `content` set to the old content plus the new text:
   - If the old content is empty, use the new text.
   - If not, remove the newlines at the end of the old content. Then add `\n\n`, then the new text.
   - If the note's `tag` does not contain `daily`, also send `tag` with `daily` added.
   - Send no other fields. Fields you leave out do not change.
5. If `put` fails because the note is stale, the note changed after you read it. Go back to step 2.

Write `content` as Markdown. Do not change or remove earlier text unless the user asks.

## Set the intention

Call `put` with `concept` set to `daily`, `path`, and `fields` set to `{"intention": "<text>"}`. If the note is new, also send `title` set to the date and `tag` set to `["daily"]`. Do not send `content`.

## Find daily notes

- To list daily notes, call `search` with no `q` and `tag` set to `daily`. The newest changes come first.
- To find a daily note by its text, call `search` with `q`.
