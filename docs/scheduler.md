# The scheduler

The dreams scheduler is one loop. Every 60 seconds, or as soon as the vault changes, it looks at every task note, works out which are due on this device, and runs each due task's runner command as a child process. It writes a receipt note for each run.

The code is in `src/daemon.rs`, `src/task.rs` and `src/runner.rs`. The kinds it reads (task, runner, run, task and runner versions) are declared as Dialog concepts in `src/concepts.rs`.

## What it schedules

Only **tasks**. A task is a member of the `Task` concept (`concepts::Task` in `src/concepts.rs`), and `task::entities` finds tasks by querying that concept. Nothing records that a note is a task: a note is one when it has the concept's required facts, with the right types.

The concept requires a path, so a deploy's frozen versions, which carry the same `dreams.task/*` facts but have no path, aren't tasks. They're members of their own concept, `TaskVersion`. The path's location doesn't matter: `tasks/*.json` is a convention, and receipts go under `runs/<path without extension>/`.

A task's runner is the note its `dreams.task/runner` points to, wherever that note lives, provided it's a member of the `Runner` concept or the `Webhook` concept. `runners/*.json` and `webhooks/*.json` are conventions too. A webhook makes HTTP requests in place of spawning a command: see [webhooks.md](webhooks.md).

Feeds aren't scheduled individually: one task pulls all of them.

### Shape

The concepts define the shape. Rust checks only the value formats that a type can't express.

| Field | Concept | Also checked in Rust |
|---|---|---|
| `path` (`dreams.note/path`) | required, text | |
| `runner` (`dreams.task/runner`) | required, entity | The note must be a `Runner` or a `Webhook`, or the task shows an error. |
| `every` (`dreams.task/every`) | required, text | A duration: `30s`, `15m`, `2h`, `1d`, `1w`. Zero is an error. |
| `prompt` (`dreams.task/prompt`) | optional, text | Webhooks and the feeds runner read none. |
| `when`, `cwd` | optional, text | A `when` that fails as a query is an error when it's evaluated. |
| `command` (on the runner) | required, text | A non-empty JSON array of strings. |
| `timeout` (on the runner) | optional, text | A duration. It defaults to `10m`. |

**A note that doesn't fit the concept isn't a task, so it doesn't appear in `dreams task list`.** That covers a missing field, or one with the wrong type, such as a runner given as text. Writes through dreams with `concept: "task"` are checked against the same concept and refused if they don't fit. A task that fits the concept but fails a Rust check is listed with an error and never fires.

| Seeded task | Runner | Runs | What it does |
|---|---|---|---|
| `tasks/pull-feeds.json` | `runners/feeds.json` runs `{exe} --json feed pull` | every 12h | Pulls every feed. Not an agent, so it has no prompt. |
| `tasks/brief.json` | `runners/claude.json` runs `claude -p …` with dreams over MCP | every 1d | Writes the daily brief into today's daily note. |

The other seeded runners are `runners/codex.json` and `runners/pi.json`. Any task you or an agent writes is scheduled the same way.

A task fires in one of two ways:
- **Plain interval:** `dreams.task/every`, for example `12h`.
- **Interval plus a `when` query:** `dreams.task/when` is a datalog query over the vault. The task fires only when the query's result rows changed since its last run, at most once per interval. The agent gets the changed rows (`+ row` / `- row`) after its prompt. That's how a task can react to new feed items or edited notes.

## Code path

```
launchd (dreams daemon install → ~/Library/LaunchAgents/io.dreams.vault-….plist)
   │  starts and keeps alive:  dreams --vault <vault> daemon
   │  (on Linux, a systemd user unit does the same)
   ▼
daemon::run                                   src/daemon.rs
   loop:
   ├─ task::tick(vault) ─────────────────────────────────────────────┐
   ├─ peer::sync(vault)        pull/push with remotes                 │
   └─ wait: poll every 2s until 60s passed OR vault.head() moved     │
                                                                      │
task::tick                                    src/task.rs  ◄──────────┘
   for each task entity (entities(): every member of the Task concept):
   ├─ recover()      a run whose receipt exists but that the device didn't finish settling (after a crash) → settle it
   ├─ evaluate(now) ─────────────────────────────────────────────┐
   │   (skip unless eval.due)                                     │
   ├─ fire(eval) ───────────────────────────────────────┐         │
   └─ after all tasks: write dreams.scheduler/last-tick (local)   │
                                                        │         │
task::evaluate                                         ◄┼─────────┘
   state  = this device's Schedule (a concept in the local repository, never synced):
            version, enabled, last-run, lease-until, requested, rows, session
   which version runs?
     deployed → load_version: TaskVersion + RunnerVersion (hash checked)
     dormant  → the live notes (only for a manual `task run --now`)
   time_due = now − (last_run or enabled_at) ≥ every
   when query? (only if time_due or requested)
     rows(when) → diff against state.rows → added / removed
       (the daemon keeps each `when` standing as a Dialog subscription: a poll
        that finds no write touching what the query reads reuses its rows)
     ignoring rows last written by this task's own session (its own writes don't wake it)
   due = deployed ∧ ¬running(lease) ∧ ¬error
         ∧ (requested ∨ (time_due ∧ (no `when` ∨ rows changed)))
                                                        │
task::fire                                             ◄┘
   ├─ claim()   compare-and-swap on local state: take a lease
   │            (runner timeout + 60s), record the pending run path
   │            → None if another process holds it (skipped)
   ├─ Vault::open_as(task session)   writes are tagged as the task's
   ├─ Context::new  scratch dir; {mcp} config, {out} file, {exe}=current_exe
   ├─ runner::spawn                         src/runner.rs
   │     argv = resolve(command)  {exe} {mcp} {out} {vault} {task} {run} {session}
   │     env  = DREAMS_* + PATH (dreams first)
   │     cwd  = task cwd, default <vault>/workspace
   │     stdin ← prompt_text(eval)  (prompt + changed rows)
   │     timeout → kill
   ├─ last_message()   {out} file if written, else stdout (≤512 KiB)
   ├─ note::put receipt  runs/tasks/<name>/<uuid-v7>.md
   │     content = last message; dreams.run/{task,version,started,
   │     finished,exit-code,error,peer}; protected
   └─ settle()   last_run = started, rows = new rows, release lease
```

For `pull-feeds`, the spawned child is the installed `dreams --json feed pull`, which runs `feed::pull` (`src/feed.rs`):
- It skips feeds that are backing off after failing (`dreams.feed/retry-after`).
- It fetches up to 32 feeds at once, with conditional requests (`ETag` / `Last-Modified`).
- It writes new items one feed at a time, then updates each feed's cache validators and backoff state.

The child's JSON report becomes the run receipt's content.

## Design points

- **Deploy freezes a version.** `task::apply` hashes the task's `every`, `prompt`, `when` and `cwd`, and the runner's `command` and `timeout`, into a content-addressed version entity. It points this device's deploy state at that version. Edits to the notes don't run until the next deploy, and `dreams task list` shows the task as changed until then. `{exe}` is resolved at each run, so a rebuilt binary is picked up without one.
- **Deploy state is per device.** Version records sync between devices, but the deploy state (enabled, leases, last run, rows) is written with `write_local` / `swap_local`. Each device decides for itself what runs there, and nothing starts on a new device until you deploy it there.
- **A first deploy doesn't fire on history.** It records the `when` query's current rows as already seen, and the interval starts counting from the deploy. So a freshly deployed task isn't due straight away.
- **A `when` query stands between ticks.** The daemon keeps one Dialog subscription per task (`task::Watches`). Dialog records which index ranges the query read, so a write outside them costs nothing, and only a write inside them re-runs the query. Subscriptions live in memory: after a restart the first poll reads everything, and the rows are diffed against `state.rows` as always. Dialog has nothing that announces a new head, so the daemon still polls `vault.head()`.
- **A task's own writes don't wake it.** A run writes as the task's own session, and `evaluate` ignores changed rows last written by that session. A task that edits notes matching its own query doesn't loop.
- **Runs survive crashes.** A run takes a lease before spawning. If the process dies after writing the receipt, `recover` finishes the bookkeeping on the next tick, without running the task again.
- **Runs are sequential.** `tick` fires due tasks one after another. A slow agent task delays the others; the runner's timeout (10 minutes by default) is the upper bound.
- **`dreams task run <task>`** (or the MCP `run_task` tool) sets `requested`. The next tick fires the task whether or not it's due.
- **The scheduler reports when it's down.** Each tick records `dreams.scheduler/last-tick` locally. If there's been no tick in five minutes, `dreams task list` says so and tells you to run `dreams daemon install`.
