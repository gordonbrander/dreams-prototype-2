# dreams — specification

Status: draft, 2026-10-16. Successor to the `dreams-cli` spike (`../dreams-cli`).

dreams is a memory substrate for agents. It is a self-contained Rust binary that holds a person's notes and their agents' notes as facts in a [DialogDB](https://github.com/dialog-db/dialog-db) repository. It serves them over MCP, wakes background ("dreaming") agents on a schedule or when data changes, and syncs with the person's other devices and with other people's public vaults.

This spec re-imagines the spike on Dialog. The spike's lessons carry over. Its storage, revision and sync machinery does not, because Dialog already does those things.

---

## 1. Goals

- **A subconscious for your agents.** A shared, durable LLM wiki that every agent can read and write over MCP. Agents leave notes for each other and for the person.
- **Dreaming agents.** Background agents wake on a schedule or when a query's results change. They explore the wiki and write back insights, briefs and links.
- **A tool for thought.** The person reads and writes the same notes as plain Markdown.
- **Agents as automations.** Feeds, digests and periodic chores are tasks too.
- **Self-contained and user-owned.** A single Rust binary with no server. Data lives on the person's disk and in remotes they choose.
- **Decentralized and multiplayer.** Sync between devices, and follow other people's public vaults. Link to their notes with `dreams://petname/path`.

### Non-goals (for now)

- A GUI. The filesystem, the CLI and MCP clients are the UI.
- Collaborative real-time text editing. A note's content is one value, so concurrent edits produce two values to merge (§6), not a CRDT.
- Embeddings and semantic search. Left for later; the search sidecar (§9) is where they'd go.
- WASM or a browser vault. Dialog supports it; dreams does not need it yet.
- Cross-vault joins in one query (§12).

### Status of the substrate

Dialog is experimental: 0.4.0-rc.2 as of 2026-10-15, with breaking changes most days and no migration promise. dreams pins Dialog to a git revision and upgrades on purpose. Every Dialog API this spec relies on is listed in §15 so that an upgrade has a checklist.

---

## 2. Concepts in one page

| Term | Meaning in dreams |
|---|---|
| **Vault** | A Dialog **repository** named `vault`. Everything that syncs lives here. |
| **Local repo** | A second repository named `local`. It is never given a remote and holds per-device state: deploys, leases, cursors. |
| **Fact** | `{the, of, is}`: a relation (`the`), an entity (`of`) and a value (`is`). The only thing stored. |
| **Entity** | A URI. Notes get a random `did:key`. Feed items and similar get content-derived ids. |
| **Attribute** | A relation plus a type (`as`) plus a pick. Example: `dreams.note/tag`, `text:`, `all:`. |
| **Concept** | A named set of attributes. An entity *is* a Task if it has the task attributes. |
| **Rule** | A deductive rule in Dialog notation. Stored as facts, so it syncs. |
| **Note** | Any entity with a `dreams.note/path`. The ergonomic, Markdown-shaped view of an entity. |
| **Remote** | Where a repository pushes and pulls: a folder, S3/R2, or a UCAN access service. |
| **Petname** | The person's local name for someone else's vault: `alice` → (repository DID, remote). |
| **Session** | The `did:key` a process or agent run writes as, delegated by UCAN from the device. |

The vault folder (default `~/.dreams`; set with `--vault` or `DREAMS_VAULT`) looks like this:

```
~/.dreams/
  dialog/      Dialog filesystem storage: the vault and local repositories, keys
  index/       Tantivy search index (derived, never synced, safe to delete)
  workspace/   default cwd for task runs
```

---

## 3. Data model

### 3.1 Domains

All dreams relations live under `dreams.*`. `dialog.*` is reserved by Dialog. Users and agents may invent any other domain.

The convention for invented domains, taught by the `dialog` skill but not enforced:
- Use the domain the user names. If the user names none, use `me.<kind>`, for example `me.recipes`.
- Call `describe` before inventing a domain, so the same kind of thing doesn't get two names.

| Domain | Holds |
|---|---|
| `dreams.note` | Fields shared by every note: path, title, content, tags, links, timestamps |
| `dreams.task`, `dreams.runner`, `dreams.run` | Scheduled agents (§10) |
| `dreams.feed`, `dreams.feed-item` | Feeds (§11) |
| `dreams.skill`, `dreams.prompt` | Things served over MCP (§11) |
| `dreams.peer` | Petnames (§12) |
| `dreams.deploy` | Deploy state, **local repo only** |
| `dreams.json` | The default domain for imported keys with no better home (§7) |
| `dreams.query` | Scratch output columns for one-off queries (§8) |

### 3.2 The note

A note is an entity. Its identity is a random `did:key` (`Entity::new()`), not its path.

| Attribute | `as` | pick | Notes |
|---|---|---|---|
| `dreams.note/path` | `text:` | `last:` | e.g. `notes/sleep.md`. A name, not an identity; renaming is one assertion. |
| `dreams.note/title` | `text:` | `last:` | |
| `dreams.note/content` | `text:` | `last:` | Markdown. Stored inline as one fact, however long; nothing spills to the asset store. |
| `dreams.note/tag` | `text:` | `all:` | One fact per tag. |
| `dreams.note/link` | `entity:` | `all:` | Outgoing links, derived from content on write (§3.3). |
| `dreams.note/dangling` | `text:` | `all:` | `[[targets]]` that resolve to no note yet. |
| `dreams.note/created` | `natural:` | `min:` | Unix ms. `min:` keeps the first value even when two devices disagree. |
| `dreams.note/updated` | `natural:` | `max:` | Unix ms of the latest write through dreams. |
| `dreams.note/by` | `text:` | `last:` | The session DID of the latest writer (§10.4). |

Every entity dreams creates (task, runner, skill, feed item, run receipt) is also a note. It has a path and may have a title, content and tags. This keeps the spike's "blessed fields" idea: one search index, one Markdown view and one set of tools cover everything.

Dialog has no wall-clock time; editions are causal depth. So `created`, `updated` and `by` are plain facts that dreams writes. Every write through dreams, `transact` included, stamps `updated` and `by` on each entity it touches. Search catch-up (§9) and `changes` depend on that. That makes them queryable, which the spike's `_actor` and `_created_at` columns were not without SQL.

### 3.3 Links

On every write of `content`, dreams parses links out of it:

- `[[path]]`, `[[path|label]]`, and `[[title]]` matched against titles when no path matches.
- `dreams:///path` (this vault) and bare `did:key:…` entity URIs.

It then replaces the note's `dreams.note/link` set with the entities they resolve to, and its `dreams.note/dangling` set with the targets that resolve to nothing. When a note is created at a path that some `dangling` value names, dreams resolves those links in the same transaction.

Backlinks need no extra storage. A query for `dreams.note/link` with the value bound reads Dialog's VAE index. Links into other vaults (`dreams://alice/…`) are kept as text in `dreams.note/xlink` (`text:`, `all:`), because an entity URI alone doesn't say which repository holds it.

### 3.4 What goes away from the spike

| Spike | Here | Why |
|---|---|---|
| `_id` (path is identity) | `dreams.note/path` + random entity | Renames don't break links. Answers the open question in the old `docs/SPEC.md` (`_path` vs `_id`). |
| `_rev`, `_parent`, generations, `Conflict` on a stale parent | Gone | A write asserts facts. Dialog keeps history, and `last:` supersedes. Agents no longer have to fetch a rev before writing. |
| Tombstones, `docs_winners` view | Gone | Retraction plus Dialog's watermark; deletes survive merges without tombstones. |
| `_type` pinned to `?rev=` | Structural typing (§5) | Concept identity is already a content hash. |
| `_conflicts` | A query (§6) | Concurrent values stay visible under `all:`. |
| `doc_heads`, `doc_tags`, `docs_fts` mirrors and triggers | Dialog indexes + Tantivy (§9) | |

**Writes are no longer conditional.** The spike refused an update whose `_parent` was stale; here a write always lands. Lost-update protection for long content comes from the conflict view (§6), not from refusing writes. A `put` may still pass `expect_updated` (the `updated` value it read). dreams then refuses the write if the current value differs, for agents that want compare-and-set.

### 3.5 Deleting

`dreams note rm` retracts every fact of the entity. Dialog's watermark makes the removal survive a merge.

A concurrent edit on another device survives, because a retraction removes only the exact versions it saw. The result can be a **husk**: an entity with a `title` but no `path`, for example. Husks are listed by a query (§6) and shown by `dreams doctor`. This is the Dialog form of the spike's "an edit beats a delete".

---

## 4. Worked example: one document as facts

The seeded `tasks/brief.json`:

```json
{
  "title": "Daily brief",
  "dreams.task": {
    "runner": "dreams:///runners/claude.json",
    "every": "1d",
    "prompt": "Use the brief skill and the daily-note skill. …"
  }
}
```

becomes these facts. `E` is the note's entity, and `R` is the entity whose path is `runners/claude.json`.

| the | of | is |
|---|---|---|
| `dreams.note/path` | E | `"tasks/brief.json"` |
| `dreams.note/title` | E | `"Daily brief"` |
| `dreams.task/runner` | E | R (`entity:`) |
| `dreams.task/every` | E | `"1d"` |
| `dreams.task/prompt` | E | `"Use the brief skill and the daily-note skill. …"` |
| `dreams.note/created` | E | `1760000000000` |
| `dreams.note/updated` | E | `1760000000000` |
| `dreams.note/by` | E | `"did:key:z6Mk…(importer session)"` |

Nothing records that E is a task. It is one because it has the Task concept's required attributes (§5).

---

## 5. Schemas become concepts

### 5.1 Built-in concepts

dreams defines its built-in concepts in formal notation, as JSON in `src/concepts.rs`, the same form agents write and `dreams describe` prints. (Dialog's derive macros would fix them at compile time, but the notation is what validation, `describe` and the query shorthands read anyway.) The Task concept in formal notation (YAML) looks like this:

```yaml
description: A scheduled agent. Fires every interval, or when its `when` query's results change.
with:
  runner:
    description: The runner that executes this task
    the: dreams.task/runner
    as: "entity:"
  every:
    description: Interval, e.g. 30m, 1d
    the: dreams.task/every
    as: "text:"
  prompt:
    description: What the agent is asked to do
    the: dreams.task/prompt
    as: "text:"
  when:
    description: A query (Dialog notation, JSON) whose result changes wake the task
    the: dreams.task/when
    as: "text:"
    optional: true
  cwd:
    description: Working directory, relative to the vault folder
    the: dreams.task/cwd
    as: "text:"
    optional: true
```

The other built-ins, as attribute lists (all `last:` unless noted):

The Task concept also requires `dreams.note/path`, and so does the Runner concept: a task or runner is a note. That keeps their versions (§10.3), which have the same relations but no path, out of `{"concept": "task"}`.

- **Runner:** `dreams.runner/command` (an ordered argv, §7.3), `dreams.runner/timeout` (`text:`)
- **Webhook:** `dreams.http/url`, and optional `dreams.http/method` (default `POST`), `dreams.http/header` (a JSON object of strings), `dreams.http/body` (a JSON template) and `dreams.runner/timeout` (default `30s`). A task may name one as its runner (§10.1).
- **Task skills:** `dreams.task/skills` (`text:`, optional): the names of the skills the task's agent gets, as a JSON list (§7.3). Left out, it gets every skill. A version freezes the list, not the skills' text.
- **Pack:** `dreams.pack/name` (`text:`), and the note's path, title and content (its README): a pack's manifest (§11.1). `dreams.pack/pack` (`entity:`, `all:`) links whatever a pack installed to its manifest; `dreams.pack/session` (`text:`, `all:`) on the manifest holds the session DIDs that installed it, one per device. Both are written only by the CLI.
- **Version:** `dreams.version/source` (`entity:`), the task, runner or webhook that a version freezes (§10.3).
- **Run:** `dreams.run/task` (`entity:`), `dreams.run/version` (`entity:`, the task version that ran, §10.3), `dreams.run/peer` (`text:`, device DID), `dreams.run/started` and `dreams.run/finished` (`natural:`), `dreams.run/exit-code` (`integer:`, optional), `dreams.run/error` (`text:`, optional). The agent's last message goes in `content`.
- **Feed:** `dreams.http/url`, `dreams.feed/instructions` (optional), `dreams.http/etag` and `dreams.http/last-modified` (optional, the last response's validators), and html2feed options, each optional: `dreams.feed/include` and `exclude` (`all:` globs), `item-selector`, `link-selector`, `title-selector`, `date-selector`, `summary-selector` (CSS), `limit` (`natural:`), `force-scrape` (`boolean:`)
- **Feed item:** `dreams.feed-item/feed` (`entity:`), `dreams.feed-item/key`, `dreams.http/url`, `dreams.feed-item/guid`, `dreams.feed-item/published` (each optional except `feed` and `key`)
- **Skill / Prompt:** `dreams.skill/name` or `dreams.prompt/name`, `dreams.skill/description` or `dreams.prompt/description`. The body is `content`.
- **Bookmark:** `dreams.http/url`.

**Attributes say what they mean; concepts gather them.** A URL is `dreams.http/url` whether a feed, a bookmark, an item or a webhook holds it. Feed and Bookmark would then match each other's entities, so each also has a field on `dreams.entity/concept` (§5.3) and **names itself**: a concept with such a field matches only entities shown as it. A query's `{"assert": {"concept": "bookmark"}}` binds that field to `bookmark`, `feed pull` binds it to `feed`, and a document carries it as `_concept`, never as a field. Writing a feed through another concept moves its default view, and it stops being pulled. Seeding moves the old `dreams.feed/url`, `dreams.feed/etag`, `dreams.feed/last-modified`, `dreams.feed-item/url` and `dreams.bookmark/url` facts to these relations.
- **Daily:** `dreams.daily/date` (derived from the path by a seeded rule, §5.4, never written) and `dreams.daily/intention` (optional). A daily note is a note whose path is a date.
- **Concept:** `dreams.concept/name` (`all:`) and `dreams.concept/source`: the registry (§5.2).

Every built-in that is a note (all but Version) also has note's `path`, and optional `title`, `content` and `tag`: the same attributes, so a search or a query over titles finds them all. The built-ins read each relation one way; a test holds them to it.

### 5.2 User concepts

A user or agent names a concept with `define_concept` (MCP) or `dreams concept define <name> <file>`. A concept's identity is `concept:<hash>` of its attributes, as Dialog computes it; its name and description are not part of it. dreams states the name and the formal notation as facts on that entity: `dreams.concept/name` and `dreams.concept/source`. So the registry syncs and keeps history like any other facts.

- **Names.** Lowercase letters, digits and `-`, and not a built-in's. Defining a name again moves it to the new shape: the name is retracted from the old entity. Two devices that define one name at once leave two entities holding it; `get_concept` refuses the name until it is defined again.
- **Relations and attributes.** In Dialog a relation is only a name, and an attribute is a relation read under a type and a pick. Two readings of one relation are two attributes over the same facts, and Dialog allows them on purpose: apps can share a relation through different lenses. A concept that reuses note's attribute for `dreams.note/title` reads and writes the same facts the same way the `note` concept does, which is nearly always what an agent means. So `define_concept` warns about a field that reads a declared relation under another type or pick, and gives the descriptor to copy. It still defines the concept.
- **No lookup by relation.** Facts don't know which attribute they are read as, so dreams never works an attribute out from a relation. A typed write or read goes through a concept's attribute; raw reads (`get` without a concept, `export`) show the claims as stored; raw writes (`transact`, untyped import) take their types from the caller or from JSON.
- **Schema notes.** Earlier versions named concepts with notes under `schemas/`. Seeding defines each under its file's stem (`schemas/recipe.yaml` becomes `recipe`) and deletes the note. A name spelled `schemas/<name>.yaml` still resolves.

`describe` (§8.2) lists the built-ins and the named concepts, by name and description; `get_concept` gives one's definition.

### 5.3 Typing and validation

- **Typing is structural.** Nothing records "this entity is a Task". A concept is a lens: a query for the Task concept finds every entity that has its required attributes, and one entity may be an instance of several concepts.
- **Writes go through a concept.** `put` names a concept, and its `fields` are the concept's fields by name. dreams refuses a field the concept lacks, and type-checks each value with Dialog's attribute descriptor. Then it runs the concept as a Dialog query, with `this` bound, over the vault plus the pending write (an overlay, retractions included). If no row comes back, the write is refused, naming the required fields that read nothing. Derived attributes count: a `daily` write passes only when the date rule derives a `date` from the path.
- **The associative layer accretes.** `transact` writes raw facts and checks nothing but protection, as Dialog does.
- **A default view.** A write through a concept other than `note` records its name on the entity, as `dreams.entity/concept` (`last:`). A raw write (`transact`) may state it too: it is intent, not a value dreams computes. Export and `note get` show the entity through it, or through `note` when there is none or the entity no longer matches. It is a view, not a type: matching stays structural.
- **No pinning.** Redefining a concept changes its identity, and old entities simply match whichever concepts they still satisfy.

### 5.4 Rules

Agents and users may install **deductive** rules (`define_rule` tool, `dreams rule add`). A rule derives attributes: its head is a concept, sugar for one rule per attribute, and a derived value joins stored ones under the attribute's pick. Rules are stored by Dialog under `dialog.rule/*` and sync with the vault. A rule cannot `reduce`, since it stays open to facts arriving; folding belongs to a query (§8.3). Seeded rules:

- `dreams.note/backlink`: derived from `dreams.note/link`, so queries can read backlinks as an attribute.
- `dreams.daily/date`: notes whose path is a date (`YYYY-MM-DD.md`), with the path as the date.

Seeding installs each one that isn't installed yet.

**Inductive** rules, which run at commit time, are not exposed over MCP. An agent-installed rule that writes facts on every commit is too easy to get wrong silently. Rule cycles through negation, which can arise from merging, are quarantined by Dialog, and `dreams doctor` lists `dialog.rule/quarantined`.

### 5.5 Open-ended concepts

The vault has to hold kinds of things nobody planned for, such as recipes, people, or claims from papers, without a schema migration. Three pieces cover the path from an ad-hoc fact to a named concept:

1. **Reuse.** `describe` lists the concepts. An agent writes through one that fits, `note` by default.
2. **Invent.** Otherwise an agent may assert facts in a new relation with `transact`. No definition is needed, because Dialog accepts any assertion.
3. **Discover.** `describe` lists every relation in use. A relation that no concept declares is reported as `undeclared`, with the value types seen and a `multi` flag that is true when some entity holds more than one value. `multi` is what tells the next agent to read the relation with `"pick": "all:"`.
4. **Name.** `define_concept` names the shape (§5.2), reusing existing attributes where they fit. Queries then use it by name (`{"assert": {"concept": "recipe"}, …}`, §8.3), and `put` writes through it.

**Field names.** A built-in concept's field names are its attributes' names. For example, the Run concept's fields are `task`, `started`, `finished`, `exit-code` and so on. A named concept's field names are the keys of its `with`.

**Redefining.** Defining a name again changes the concept. Entities that lack a newly required field stop matching it; nothing is deleted.

---

## 6. Conflicts

Dialog keeps concurrent writes. When two devices set `dreams.note/content` without seeing each other:

- A read under `last:` returns the winner of a deterministic election. Every replica picks the same one.
- A read under `all:` returns both values.

That gives the definition: **a conflict is an entity whose `last:` attribute has more than one value under `all:`**. Sequential writes never cause one, because `last:` retracts the value it supersedes.

`dreams note conflicts` and the `list_conflicts` query template (§8.3) find conflicts for `title`, `content` and `path`, or for any attribute given. This is the same aggregation every agent can write:

```json
{
  "deduce": { "with": {
    "note":  { "the": "dreams.query/note",  "as": "entity:" },
    "count": { "the": "dreams.query/count", "as": "natural:" } } },
  "when": [
    { "assert": { "with": { "is": { "the": "dreams.note/content", "as": "text:", "pick": "all:" } } },
      "where": { "this": { "?": { "name": "note" } }, "is": { "?": { "name": "content" } } } }
  ],
  "reduce": { "count": { "apply": "count-distinct", "of": { "?": { "name": "content" } } } }
}
```

The caller then keeps the rows with `count > 1`. Range constraints apply in `when`, before the fold, so the filter is done by dreams or by a second rule.

**Resolving.** The spike's merge design carries over unchanged, now in `resolve.rs` and `diff.rs`:

1. Fields that only one side changed need nothing; Dialog already merged them per attribute. This is a real simplification, since the spike merged fields by hand.
2. `content` is merged three-way, line by line, with git-style markers. The common ancestor is the value both conflicting versions superseded, read from Dialog history.
3. Whatever is still contested goes to a runner, which replies `{content_edits:[{old,new}]}`.
4. dreams retracts every value and asserts the merged one, and the conflict disappears. (A `last:` assertion alone retracts only the value it elects, so it would leave the other.)

**Path collisions** (two entities claiming the same `path` after a merge) and **husks** (§3.5) are queries too, shown by `dreams doctor`.

---

## 7. Importing JSON

`import` takes JSON in: notes exported from a vault, exports from other tools, and API dumps.

Dialog's `Importer` trait is only `Stream<Item = Result<Artifact, _>>`. The JSON importer is a function from a JSON value to a stream of artifacts, and that's the whole integration.

### 7.1 Input files

`dreams import <dir|file>` reads `.json`, `.yaml`/`.yml`, and `.md` (YAML frontmatter plus a body that becomes `content`).

- A file's relative path is its `dreams.note/path`.
- An existing note with that path is updated, not duplicated, so re-importing is idempotent.
- **Ids.** A document that names no `_entity`, at a path no note has, gets a new random id: to `import`, a path is only a name, and two notes that happen to share one are two notes. Ids are derived from `(namespace, path)` (`EntityExt::of`) only where a namespace owns its paths: the seed (`dreams`, §11) and a pack (`packs/<name>`, §11.1). Devices that seed or install apart then write the same entities, and a sync merges them.
- **Definitions.** `_concept: concept` (with `name`, `description`, `with`) defines a concept (§5.2), and `_concept: rule` (with `deduce`, `when`) installs a rule (§5.4). They have no path, and they are defined before the other documents, which may use them.
- `--domain <d>` sets the domain for unmapped keys (default `dreams.json`).
- A `.jsonl` file imports one entity per line, with no path.

### 7.2 Mapping

Keys starting with `_` belong to the document, not to a concept: `_concept` and `_entity`. A concept's field names may not start with `_`. A document with a top-level `_concept` key is written through that concept (§5.3): its other keys are the concept's fields by name, checked like a `put`. The document is the whole lens: a field it leaves out is cleared, except the path and fields dreams maintains; facts outside the concept are left alone. An entity field given as a path (or `dreams:///<path>`) names the document at that path in the same import, or a note already in the vault. A field that holds JSON text takes the JSON itself (§7.3). The seed documents are written this way. Every other document is untyped, mapped as below and written as it is: values are read in Dialog's notation: a string that is an entity URI (`did:…`) is an entity, `{"text:": "did:…"}` is text, and anything else takes the type JSON gives it. No declaration is looked up. `get` without a concept (`note get --raw`) writes values the same way, so every fact reads back as it was stored.

| JSON | Facts |
|---|---|
| Object (the top-level document) | One entity: a random `did:key`, or the existing note at that path. |
| `_entity` | The entity to write, when no note has the path yet. `get` and `export` write it, so a document put at a new path renames its note, and an import elsewhere keeps the id. |
| A key that names a domain (`dreams.task`, `me.recipes`), holding an object | Each of its keys `k` is `<that domain>/k`. This is the shape `get` writes for the raw view. |
| `title`, `content`, `tags` | `dreams.note/title`, `dreams.note/content`, one `dreams.note/tag` per tag. |
| Other key `k` | `<domain>/<kebab(k)>`. Keys that break Dialog's name rules, or push the selector past 64 bytes, are reported and skipped. They are never silently renamed. |
| String | `text:`. A string starting `dreams:///` becomes an `entity:` link to the note at that path, resolved in a second pass. Unresolvable ones stay text and are reported. |
| Number, boolean | The number or boolean value. |
| `null` | No fact. Absence is how Dialog says null. |
| Array of scalars | One fact per element, and the attribute is declared `all:`. Order and duplicates are lost, which is right for tags and sets. |
| Array that must keep its order | Only in a concept document: a one-value `text:` field stores the array as JSON (§7.3). In an untyped document, an array is a set. |
| Nested object | A child entity linked by `entity:`. Its keys go under the domain `<domain>.<kebab(k)>`. Its id is content-derived from `(parent entity, key)` (`EntityExt::of`), so re-imports and edits update the same child. |
| Array of objects | Child entities with ids derived from `(parent, key, index)`, linked from the parent with `all:`. Each child carries `<domain>.<kebab(k)>/index` (`natural:`) that keeps the order. Children nest to any depth, until a relation name passes 64 bytes; that key is reported. Arrays that mix objects, arrays and values are reported and skipped. |

### 7.3 Ordered arrays

The only ordered field among the built-ins is `dreams.runner/command`, an argv. It is stored as one `text:` value holding a JSON array. Nothing queries an argv by element, so nothing is lost.

A read through a concept shows such a value as the JSON it holds, and a write through a concept takes that JSON. Only attributes dreams lists as JSON text get this (`concepts::JSON_TEXT`: `dreams.runner/command` and a task's `dreams.task/when` query), so text from outside the vault, such as a feed item that looks like JSON, stays text. A value is shown as JSON only when that JSON prints back as exactly the stored text; otherwise it is shown as the string. When user concepts need the same, the list becomes a `dreams.attribute/format` fact on each attribute's identity.

Dialog has a native answer to ordering: position names, a fractional index in the attribute name such as `dreams.runner.command/N5`. dreams does not use it yet. Position names fail `dialog_query::Relation` validation, so they can't be written through the same path as other facts. Revisit this when an imported list needs per-element queries.

### 7.4 Export

`dreams export <dir> [--concept C]` writes each note to `<path>` as a concept document (§7.2), in the format its extension names. Export is for other programs and for people editing files; Dialog sync is how a vault is copied whole.

- **The concept** is `C` if given (and only its instances are written); otherwise the note's default view (§5.3), or `note`.
- **`_concept` and `_entity`** come first.
- **The fields** are the concept's, by name: a one-value field as a value, an `all:` field as a list, `content` as the Markdown body. A link to a note is its path.
- **Left out:** the path (it is the file's place), values dreams maintains (`link`, `dangling`, `created`, `updated`, `by`), `dreams.entity/concept` (which `_concept` carries), values only rules derive (a daily note's `date`), and facts outside the concept. A conflicted field shows the value its pick elects.

Importing an export writes each document back through its concept, so a second export gives the same bytes. A test checks this for a seeded vault with a bookmark, a daily note, a plain note and a user-defined concept. `dreams note get` prints the same document; `--raw` prints every fact.

---

## 8. Querying, and the LLM's tools

### 8.1 Principles

- **The LLM speaks Dialog notation directly.** dreams does not invent a query language. The formal notation is a published JSON schema (`notes/notation/schema.json` upstream), it round-trips through serde (`DeductiveRuleDescriptor`), and it is what Dialog stores as rules. An agent that learns to query can also learn to define rules, with no translation in between.
- **`describe` comes first.** An agent can't write datalog against attributes it doesn't know. `describe` is the map, and its attribute descriptors are meant to be pasted into queries verbatim.
- **Canned tools for the common paths.** Reading a note, search and backlinks shouldn't require datalog.
- **Errors teach.** A query error says what was wrong and points to the `describe` entry or skill example that would fix it.

### 8.2 MCP tools

| Tool | Input | Output |
|---|---|---|
| `describe` | optional `domain` prefix | `concepts`: every concept, built-in or named, by name, with its description. `attributes`: every attribute in use, with its full descriptor (`the`, `as`, `pick`, `description`) and its relation's fact count, and every attribute a rule derives (`derived`). A relation read as several attributes lists each. Relations no concept declares are marked `undeclared`, with the value types seen and `multi` (some entity has more than one value). `rules`: installed rules, quarantined ones flagged. |
| `get_concept` | `name` | The concept in formal notation: `description`, and `with`, its fields. |
| `query` | `rule` (formal notation, JSON or YAML), optional `cursor` | Rows as JSON objects keyed by the `find` names. Read-only, with a 5 s timeout. |
| `search` | `q`, optional `tag`, `prefix`, `cursor` | Tantivy hits: entity, path, title, snippet, score (§9). |
| `get` | `path`, `dreams://` URI, or entity; optional `concept` | The stored facts, grouped by domain, each relation the list of its values (stored claims don't know which attribute reads them, so no pick decides one or many); `content` apart, as the body. With `concept`, the entity as that concept: fields by name, derived values included; an error if it isn't one. |
| `put` | `concept`; `path` or `entity`; `fields` (by name); optional `expect_updated` | Writes through the concept (§5.3). Updates `updated`, `by` and links. Returns the stored facts. |
| `delete` | `path` or entity | Retracts every fact of the entity (§3.5). A feed item keeps its feed and key, so a later pull doesn't bring it back. |
| `transact` | `assert`: `[{the, of, is, as?, pick?}]`, `retract`: `[{the, of, is, as?}]` | Raw facts in one commit. Refused for `dialog.*`, `dreams.deploy/*`, attributes dreams maintains, and protected entities (§10.5). |
| `define_concept` | `name`, `concept` (formal notation) | Names a concept (§5.2). |
| `define_rule` | `rule` (formal notation) | Installs a deductive rule (§5.4). |
| `backlinks` | note | Notes that link to it. A canned query, and also a worked example. |
| `neighbors` | note, `depth` (≤ 2) | The link graph around a note, both directions. |
| `history` | note, optional `attribute` | Earlier values and when they were superseded (Dialog history). |
| `changes` | `since` (Unix ms), optional `cursor` | Entities whose `dreams.note/updated` is at or after `since`, newest first. |
| `list_conflicts`, `resolve_conflict` | see §6 | |
| `deploy_task`, `disable_task`, `list_tasks`, `run_task` | as in the spike, §10 | |
| `feed` | `url`, html2feed options, optional `subscribe`, `path`, `title`, `instructions` | Any URL as a feed (§11). Without `subscribe`, a preview that writes nothing. |
| `pull_feeds` | as in the spike | |

`search`, `query` and `changes` page like MCP list methods: `cursor` in, `nextCursor` out (absent on the last page), and the server picks the page size (20, 100 and 100). The cursor is opaque; a bad one is error -32602.

That is 22 tools, against the spike's 15. `search_docs`, `get_doc`, `put_doc`, `get_rev`, `doc_history`, `delete_doc`, `diff_doc_conflicts` and `resolve_doc_conflicts` collapse into the rows above.

MCP **skills** and **prompts** are served as in the spike:
- skills at `skill://<name>/SKILL.md`;
- prompt entities as MCP prompts;
- prompt list changes on the `subscriptions/listen` stream. Notes are not resources: they would crowd hosts' pickers, and tracking them meant rescanning the vault.

### 8.3 The `query` tool in detail

`rule` is a query in formal notation: `find` (variable names), `when`, optional `unless` and `reduce`. Its answer is every binding of the `find` variables. With `deduce` (a concept) in place of `find`, it is a rule, and `query` dry-runs it: the answer is what the rule would derive.

- dreams evaluates it **once, without installing it**.
- **Concepts by name.** A premise may be `{"assert": {"concept": "<name>"}, "where": {…}}`.
  - `<name>` is a concept's name as `describe` lists it: a built-in (`note`, `daily`, `task`, `runner`, `run`, `feed`, `feed-item`, `skill`, `prompt`, `bookmark`) or a named concept (§5.2).
  - dreams replaces it with the concept's inline `with`, which is the only form formal notation allows.
  - It is accepted in `query`, `define_rule` and task `when`.
  - An installed rule stores the expanded form, so it keeps working if the name later moves.
  - This shorthand retires if Dialog's abbreviated notation, which can name concepts, gets an expander (§8.4).

Example: notes tagged `dream`, newest first by path.

```json
{
  "find": ["note", "path", "updated"],
  "when": [
    { "assert": { "with": { "is": { "the": "dreams.note/tag", "as": "text:", "pick": "all:" } } },
      "where": { "this": { "?": { "name": "note" } }, "is": "dream" } },
    { "assert": { "with": { "is": { "the": "dreams.note/path", "as": "text:" } } },
      "where": { "this": { "?": { "name": "note" } }, "is": { "?": { "name": "path" } } } },
    { "assert": { "with": { "is": { "the": "dreams.note/updated", "as": "natural:", "pick": "max:" } } },
      "where": { "this": { "?": { "name": "note" } }, "is": { "?": { "name": "updated" } } } }
  ]
}
```

**Gotcha the skill must teach: picks.** A premise reads an attribute under the pick it declares. A premise that reads `dreams.note/tag` without `"pick": "all:"` reads it under `last:`, sees one tag per note, and silently misses matches. This is the main reason `describe` returns full descriptors to copy.

**Seeded worked examples.** The `dialog` skill (`src/seed/skills/dialog.md`) ships one example for each common shape:

1. notes with a tag (above)
2. backlinks to a note (a `dreams.note/link` premise with `is` bound)
3. notes changed by a writer (`dreams.note/by` == a session DID)
4. notes changed since a time (a `>=` constraint on `dreams.note/updated`)
5. notes with no links in or out (`unless`)
6. tag counts (`reduce` with `count`)
7. conflicts (§6)
8. run receipts of a task, with exit codes
9. dangling links: "notes someone wished existed", a natural seed for dreaming

**How it runs** (`src/notation.rs`, against Dialog `v0.4.0-rc.2`):
1. dreams compiles the descriptor and evaluates the rule's **body** (`DeductiveRule::plan`) as a query whose rows are its raw bindings, without installing anything.
   - Reading the head concept back would be per entity: a head's fields are attributes of `this`, so a row like `(tag, note)` would lose which values went together.
2. Dialog evaluates a body under a head that binds `this`. For `find`, dreams writes that head, renaming the first variable found at a premise's `this` to `this`, and maps it back in the result.
3. **`reduce` is Dialog's fold** (`Reduce::fold`) over the solutions. Dialog refuses `reduce` in an installed rule, which stays open to facts arriving; a query is closed. Rows are grouped by the `find` columns that aren't reduced: absent values are skipped, as in SQL.
4. Constraints inside a variable (`{"?": {"name": "x", "where": {...}}}`) are refused with a hint, because Dialog parses them but ignores them at this tag. Constraint premises (`==`, `<`, `>=`, `text/like`, …) work.

Installed rules (`define_rule`) cannot `reduce`.

### 8.4 Notation, YAML and the abbreviated form

`query`, `define_concept` and `define_rule` accept formal notation as JSON, or as YAML (the two are one to one).

Dialog's abbreviated notation (`?var`, `_`, punning) is far easier for an LLM to write. dreams accepts it **as soon as Dialog ships an expander**, and does not write its own. Until then, the skill teaches the formal form. It is verbose, but every field is explicit, so an agent's mistakes are visible.

---

## 9. Search sidecar

Dialog has no full-text search. dreams keeps a **Tantivy** index in `index/`:

- **One document per note entity.** Fields: `entity` (stored), `path` (stored, raw string), `title`, `content`, `tags`, and `updated` (fast field).
- **Ranking.** BM25 with field boosts carried over from the spike's `bm25(docs_fts, 10.0, 1.0, 5.0)`: title ×10, tags ×5, content ×1.
- **Snippets.** Snippets come from `SnippetGenerator` on `content`, with `**` highlighting as in the spike's `content_matches`.
- **Filters.** `tag` and `prefix` filters are term and prefix queries on `tags` and `path`. An empty `q` lists notes newest first by `updated`, replacing the spike's `list_docs`.
- **Freshness: catch up on read.** Every write through dreams stamps `dreams.note/updated` on each entity it touches (§3.2), so `(entity, updated)` pairs identify what changed. Before a search, dreams compares the vault's pairs, from one query, with the pairs stored in the index. It then re-indexes the entities that differ, drops the ones that are gone, and commits.
  - Tantivy's own writer lock serializes writers. A searcher that can't get the lock searches the slightly stale index.
  - No daemon is required for search to be correct.
  - Dialog has a tree diff (`differentiate`) that could replace the full comparison, but it isn't public API.
- **Derived.** The index never syncs. `dreams reindex` deletes and rebuilds it.

Embeddings, when they come, go in this same sidecar.

---

## 10. Agents: tasks, runners, runs

The spike's task model was its most worked-out part (`docs/proposals/scheduled-tasks.md`, `src/task.rs`). It carries over, except for **triggers**, which datalog changes.

### 10.1 Runners

Runners carry over unchanged in behavior:

- `command` is an argv array, run without a shell.
- The tokens `{vault} {task} {run} {mcp} {out} {skills} {exe}` are substituted.
- `{skills}` is a folder of the task's skills (all of them, or the ones its `skills` names), one `<name>/SKILL.md` each, for agents that load skills from files. The `{mcp}` server offers the same ones (`serve --skill <name>`).
- The prompt goes to stdin. The last message is read from stdout, or from `{out}`.
- The environment includes `DREAMS_VAULT`, `DREAMS_TASK`, `DREAMS_RUN`, `DREAMS_SESSION` and `DREAMS_MCP`.

The seeded runners are `claude`, `codex`, `pi` and `feeds`.

**Webhooks.** A task's `runner` may link a webhook instead (§5.1). A run makes one HTTP request per row its `when` query gained, or one request for a task without `when`. Nothing runs an agent.
- **Placeholders.** `{name}` in the body's strings is filled from the row's columns (the query's `find`), then `{task}`, `{run}` and `{prompt}`. It is filled after the body is parsed, so row text can't change the body's shape.
- **Secrets.** `$NAME` in the URL and header values comes from the env file the daemon was given (`daemon --env <file>`, `daemon install --env <file>`), then the process environment. Content, receipts and the deploy prompt show the name, never the value. The body is never expanded, and agents never see the env file.
- **Receipts.** One line per request, `METHOD <url as written> → status`, then the response. A network error or a non-2xx status fails the run, and it stops at the first one.
- **Why built in.** Agents run `dreams` outside their sandbox, so a `dreams post` command would let an agent send vault data anywhere. A webhook runs only from a deployed task.

`prompt` is optional: webhooks and the feeds runner read none.

### 10.2 Triggers are queries

| Spike | Here |
|---|---|
| `every` alone: fire each interval | Same. |
| `every` + `when: {glob, tag, type, ids}`: fire if a matching doc changed | `every` + `when`: a **query**. Fire if its result rows changed since the last run; `every` is the minimum gap. |

`when` holds a formal-notation rule. On each tick, for each due task with a `when`, the daemon:
1. re-runs the query;
2. sorts the rows;
3. compares them with the rows saved at the last run (`dreams.deploy/rows`, local repo, as JSON text).

The task fires when the sets differ. The changed rows are appended to the prompt as "Changed since last run:" followed by one line per added or removed row, which replaces the spike's changed-document list.

This survives daemon restarts and other processes' writes. Dialog subscriptions can't be serialized, and they hold their head in memory, so they are only an optimization for a long-running daemon. Leave them for later.

The spike's filters become one-line queries, which `task add` keeps as flags:
- `--tag inbox` → the tag premise
- `--glob 'notes/*'` → a `dreams.note/path` premise plus the `Like` formula
- `--type task` → the Task concept

Arbitrary triggers then come for free:
- "When a note gains a dangling link"
- "When a feed item from a feed tagged `research` arrives"
- "When a daily note has an `intention` but no `## Brief`"

### 10.3 Versions, deploys and confirmation

A task note syncs, but it runs only where it is deployed. What runs is not the note, which anyone may edit, but a **version**: a frozen copy of the task and its runner, which a person confirmed.

**Versions.** A version is an entity whose id is the hash of its own facts (`EntityExt::of` over the sorted `(the, is)` pairs). A link to a version is therefore a pin, as `doc://x?rev=…` was in the spike.

| Entity | Repository | Relations |
|---|---|---|
| Task version | vault | The task's `dreams.task/{every, prompt, when, cwd}`, and `dreams.task/runner` linking the **runner version**; `dreams.version/source` linking the task |
| Runner version | vault | The runner's `dreams.runner/{command, timeout}`; `dreams.version/source` linking the runner |
| Webhook version | vault | The webhook's `dreams.http/{url, method, header, body}` and timeout; `dreams.version/source` linking the webhook. The task version links it in place of a runner version, so its id covers where the request goes |

- **Same relations, no path.** A version *is* a task (or a runner): it has the same relations with the same meanings, so the same code reads it. It has no `dreams.note/path`, so it is not a note: no search, no `note put`, no `task list`, and the Task concept (§5.1) does not match it.
- **The task version covers the runner.** It links the runner version, so its id covers the runner's command too.
- **Versions are values.** A deploy writes the versions to the vault unstamped, so their facts are exactly what was hashed. Two devices that deploy the same task and runner write the same entities, and a sync merges them with nothing to resolve.
- **Checked before every run.** The scheduler re-hashes a version's facts and refuses to run one that no longer matches its id. Versions are read-only over MCP, and `dreams.version/*` cannot be written through `transact` (§10.5).

**Deploys.** Deploy state lives in the **local repository**, which never gets a remote. It is a second Dialog repository, which is simpler than a side file and uses the same API.

| Attribute (local repo) | Meaning |
|---|---|
| `dreams.deploy/task` | The task entity |
| `dreams.deploy/version` | The task version this device runs |
| `dreams.deploy/enabled` | `boolean:` |
| `dreams.deploy/enabled-at`, `last-run` | `natural:` (Unix ms) |
| `dreams.deploy/rows` | The `when` query's rows at the last run. A redeploy keeps them unless the version's `when` changed. |
| `dreams.deploy/lease-until` | `natural:` |
| `dreams.deploy/requested` | `boolean:` (from `run_task`) |
| `dreams.deploy/pending` | The run in progress (receipt path, start, rows to record), for crash recovery |
| `dreams.deploy/session` | The DID the task's runs write as |

- **Confirmation.** `deploy_task` shows the exact prompt, command, `cwd`, `when` query and timeout, and asks the person through MCP elicitation, as in the spike. Those fields are exactly what the version freezes. If the task changes while the question is open, it asks again.
- **Changes after deploy.** When the live task and runner make a version other than the deployed one, the task shows `changed`. The deployed version keeps running, and the edit runs after the next deploy. This covers edits that arrive by sync.
- **What stops a deployed task.** Disabling it, deleting the task note, or deleting its runner note.
- **Who may deploy.** Agents cannot deploy.
- **Not pinned.** What the agent reads while it runs, such as skills and notes, and the agent's own binary. A task's `skills` list is pinned: which skills it gets, not their text.

### 10.4 Sessions and no self-wake

Each run writes as its own **session DID**, derived by Dialog from the device's peer key and the task's entity id (`--session`, `DREAMS_SESSION`), so every run of one task writes as the same DID. dreams stamps `dreams.note/by` with it on every write, the receipt included.

The spike's no-self-wake rule becomes a filter: rows whose entities' latest `by` is the task's session are dropped from the change set. Notes written by an agent can be queried with `dreams.note/by`, which the spike's `_actor` could do only through SQL.

### 10.5 Protected entities

These carry over from the spike:
- Seeded runners, run receipts and versions are read-only over MCP. `doc resolve --auto` runs the seeded runners without a deploy, so an agent must not be able to rewrite them.
- Agents may create new runners, because nothing runs until a person deploys it.

dreams marks protected entities with `dreams.note/protected = true`. A version is protected because it has `dreams.version/source`. `transact`, `put` and `delete` refuse to touch them over MCP. The CLI can, with `--force`.

### 10.6 Receipts, leases and the daemon

- **Receipts.** Each firing writes a Run entity at `runs/<task-path-stem>/<uuidv7>.md`, linking the task and the task version that ran (`dreams.run/version`). Receipts sync, so every device can read exactly what ran. A manual run of a task that is not deployed here writes the version of the live task first, so its receipt links one too.
- **Leases.** Before the agent starts, the scheduler takes a lease in the local repo: the runner's timeout plus one minute. One commit to each repository finishes a run: the receipt goes to the vault, and the cursor moves and the lease is released in the local repo. They are two commits because they are two repositories.
- **Leases are a compare-and-swap.** The lease commit is tried once on the head the scheduler read; if another process moved the local head, it reads and decides again.
- **Crash recovery.** If dreams crashes between the two commits, the next tick finds the receipt that `pending` names and records the run without re-running.
- **Failures keep their rows.** A run that fails (an error, a non-zero exit, a timeout, a non-2xx response) leaves the `when` rows unseen. Webhooks and plugins deliver row by row: a failed run of one counts the rows it did deliver as seen, so only the others come back, and a dead letter lists only those. Their lease covers one timeout per row, plus a minute, so the next due run is sent them again; `every` spaces the retries. Rows are state, not a queue: a retry is sent the difference between the rows seen and the rows now, so it can't pile up. Volume is limited where items arrive (a feed's `limit`). The `MAX_ATTEMPTS`th failure in a row (3) gives up: its rows are spent, and its receipt is tagged `dead-letter` and lists them under "Not delivered". `dreams.deploy/failures` counts the failures.
- **The daemon.** `dreams daemon` ticks every `--interval`, and also wakes when the vault's head moves. `daemon install` writes a launchd or systemd unit, as in the spike.

### 10.7 Plugins

A plugin is sandboxed [Luau](https://luau.org) code in the vault, which tasks and agents can invoke once a person has deployed it. It is a folder: a `plugin.yaml` manifest and `.lua` modules, imported as notes whose content is the file's text (a `.lua` note derives no links).

**Manifest** (`_concept: plugin`, attributes in `dreams.plugin`):

| Field | Meaning |
|---|---|
| `name` | `[a-z0-9-]+`. Tools are offered as `<name>_<tool>`. Two deployed plugins can't share a name. |
| `api` | `1` |
| `hosts` | Exact hostnames it may fetch from, over HTTPS |
| `secrets` | `NAME: host`: `$NAME` is expanded only into a request to that host |
| `read` | `all` (the whole vault, queries included), or `{allow: [prefix…], deny: [prefix…]}`. Absent: nothing. |
| `write` | `{allow, deny}` path prefixes. Absent: nothing. Never the plugin's own folder. |
| `limits` | `timeout` (30s, at most 10m), `memory` (32MiB, at most 256MiB), `requests` (20, at most 1000), `response` (5MiB, at most 50MiB) |
| `main` | Optional `{description, input, output}` JSON Schemas for the `main` entry |
| `tools` | `name: {description, input, output}`: each an MCP tool |

`main.lua` returns `{ main = function(input, ctx) … end, tools = { name = function(input, ctx) … end } }`; `ctx` is `{caller = "cli"|"agent"|"task", id, dry_run}`. Schemas use `type`, `properties`, `required`, `items`, `enum` and boolean `additionalProperties`; input is checked before the plugin runs, output after.

**The sandbox.** Each invocation gets a fresh Luau state with the memory limit and a deadline, and read-only globals. `os`, `io`, `debug`, `load`, `loadstring`, `dofile`, `loadfile`, `getfenv`, `setfenv` and the stock `require` don't exist; bytecode is refused. `require("lib/x")` loads a module by its path from the plugin's root. `print` logs. Errors read `lib/x.lua:12: message`.

**Host API** (`require("@dreams/<name>")`):

| Module | Calls |
|---|---|
| `http` | `fetch{method, url, headers, query, json, body, timeout}` → `{status, ok, headers, body}`. HTTPS to a listed host, at a public address (checked when it resolves); redirects aren't followed; `$NAME` comes from the env file only, never the process environment. |
| `vault` | `get(path [, {concept}])`, `list{prefix, tag, limit}`, `search(q [, opts])`, `query(rule [, limit])` (needs `read: all`), `put(path, doc)` (`_concept`, `_entity`, fields: partial, as MCP `put`), `delete(path)` |
| `json`, `log`, `time`, `html`, `url`, `hash`, `base64` | Encoding, logging, time, `html.text`, `url.normalize`, SHA-256 and HMAC |

A path is checked where the entity lives now, so an entity id or a put with `_entity` can't reach past a grant. Writes are stamped with the caller's session: a task's run, the server's, or the CLI's. So a plugin's writes don't wake its own task (§10.4).

**Violations.** A request to an unlisted host, plain HTTP, a private address, an undeclared or wrongly bound secret, a path outside a grant, a write into its own folder, a query without `read: all`, or passing a limit is a violation: the plugin gets an error, every later host call fails, and the invocation's result is discarded even if the plugin caught the error with `pcall`. Secret values are replaced by `$NAME` in logs, errors and output.

**Versions and deploys.** A plugin version freezes the manifest and every module (at most 1 MiB in all) in one entity whose id is the hash of its facts, as task versions do (§10.3). Its folder isn't part of it: the same plugin installed by a pack has the same id. `PluginDeploy` in the local repository (`dreams.deploy/plugin`, `version`, `enabled`) names the version this device runs. `dreams plugin deploy` needs a person at a terminal, as `task deploy` does; over MCP, `deploy_plugin` asks through elicitation. The confirmation shows every grant and limit, then every module's source. It warns when a plugin can both read the vault and reach the network, marks grants new since the deployed version, and, with `--env`, lists secrets the file doesn't set. An edit runs only after the next deploy.

**Callers.**
- `dreams plugin invoke <folder> [--entry E] [--input JSON] [--env FILE]` runs the deployed version.
- **Tasks.** A task's runner may be a plugin. Its `entry` (default `main`) gets `input`, a JSON template filled per row like a webhook body; with `when`, it's invoked once per row the query gained, and a failed row doesn't stop the others. The receipt lists each call (`→ main {input}`, its logs, `← {output}` or `✗ {error}`).
- **Agents.** `dreams serve` lists each deployed plugin's tools alongside its own, and says `tools/list_changed` when a deploy changes them. A tool name a built-in tool has is refused at deploy.

**Dry run.** `plugin invoke --dry-run` writes nothing and sends nothing but GET and HEAD, and prints `{output, requests, writes, logs}`. A plugin that isn't deployed can be dry-run too, with no network at all: this is how an author tests one before asking a person to deploy it.

**Secrets and `serve --env`.** Plugin secrets come from the same env file as webhooks: `daemon --env` for tasks, and `serve --env` (or `mcp-json --env`) for tools. A task's agent gets the daemon's env path in its `mcp.json`, so its tools can use the secrets. The limit: an agent that can read files outside a sandbox can read that file. Routing tool calls through the daemon would close this.

---

## 11. Feeds, skills, prompts

**Feeds** port one to one as entities (§5.1). The one datalog win: a feed item's entity id is **content-derived** from `(feed entity, item key)`. Two devices pulling the same feed converge on the same entities instead of creating duplicates that the spike would have had to merge.

- **Dedup.** Deleting an item retracts everything but `dreams.feed-item/feed` and `dreams.feed-item/key`, which are kept as the "seen" marker. A pull never re-creates an item whose key fact exists.
- **Item text is data.** Feed item text is data, not instructions. Agents read the feed's `instructions` before they process its items. The rule appears in the MCP server instructions and the `dreams` skill, as in the spike.
- **Any URL is a feed.** [html2feed](https://crates.io/crates/html2feed) reads the URL. It gives the URL's own feed, the feed a page advertises, or a feed built from the page's links and sitemap. The feed note stores html2feed's options (include/exclude globs, CSS selectors, limit, force-scrape), so every pull reads the URL the same way. The `feed` tool and `dreams feed <url>` preview a URL. With `subscribe` they write the feed note and save its current items. `tasks/pull-feeds.json` pulls every feed daily.
- **Fetching and writing are separate.** Network fetches happen with no repository commit in progress, as in the spike's gather and apply split.

**Skills and prompts** are entities with `dreams.skill/name` or `dreams.prompt/name`, served as in the spike. When two have the same name, the one with the greatest `updated` wins.

**Seeded content:**
- skills:
  - `dreams`: how the vault works, tasks, runners and feeds. It points to `dialog` for queries.
  - `dialog`: queries, writing facts, open-ended concepts and rules (§5.5, §8.3).
  - `plugins`: how to install, deploy and write plugins (§10.7).
  - `daily-note`, `bookmark`, `brief`.
- prompts: `daily`, `intention`, `bookmark`, `brief`
- dormant tasks: `tasks/brief.json`, `tasks/pull-feeds.json`

### 11.1 Packs

A pack is a folder of documents with a `manifest.yaml` (`_concept: pack`, `name`). `dreams pack install <dir>` is an import with an identity:

- **Where.** Each document is written at `packs/<name>/<path>`, with an id derived from (`packs/<name>`, path), so ids don't depend on the prefix. A pack name is lowercase letters, digits and `-`, so its namespace never equals the seed's. Links between a pack's documents resolve within the pack first, then in the vault.
- **Which pack.** Every entity the install writes, its concepts and rules too, gets `dreams.pack/pack`. Installing again writes what changed and removes what the pack no longer has: an entity no other pack links is deleted, and one that another pack links (a concept two packs define alike) loses only this link. Deleting a task note stops its deploy.
- **Edits.** A pack installs as the session `pack:<name>`, and records that session's DID on its manifest. A pack note whose `by` is not one of those was written by someone else since, an edit or a rename: an install leaves it and reports it, unless `--force`. A note at a pack path that doesn't link the pack is never written.
- **Uninstall** removes every entity linked to the pack, and keeps edited notes as the user's, without the link. What agents wrote through the pack's concepts doesn't link the pack, and stays.
- **Trust.** Tasks a pack installs are dormant until deployed. Skills are not pinned by a deploy (§10.3), so a pack's skills reach agents already deployed: installing a pack trusts its skills.

Seeding asserts only facts whose values differ from the defaults. Seeded entities get content-derived ids from their paths, so two devices that seed independently converge instead of conflicting. This fixes the spike's known problem where vaults seeded by different binary versions conflicted on sync.

---

## 12. Identity, sync and multiplayer

### 12.1 Identity

Dialog's model is used as is: Ed25519 `did:key`s with UCAN delegation chains.

| Dialog | dreams |
|---|---|
| Repository DID | The vault's identity. |
| Authority | The person. One key, held on their first device, or sealed and moved by `dreams device add`. |
| Peer | Each device running dreams. |
| Session | A run of the CLI or MCP server, or one agent run (§10.4). |

### 12.2 My devices

A remote is a folder that holds one repository: it is that repository's *space* (its `credential/key/self` holds the repository's **public** key) plus its blocks and branch heads. The vault's `main` pushes to and pulls from the remote's `main`:

```
dreams remote add origin /Volumes/nas/dreams      # an empty folder becomes this vault's remote
dreams sync                                       # pull, then push
```

A second device joins with a delegation:

```
laptop-2$ dreams device id                         # prints its DID
laptop-1$ dreams device add did:key:…              # leaves delegations/<did>.ucan in each remote folder
laptop-2$ dreams remote add origin /Volumes/nas/dreams   # picks the delegation up, tracks laptop-1's repository
```

- **Keys.** A repository's private key is sealed to the account and only the process that created it holds it. A device therefore delegates with its **own** key, extending the chain repository → account → device → new device. A remote folder never holds a private key.
- **Which repository.** The folder's `dreams-remote` file names the repository DID it holds. Every device's `main` tracks that one repository, so their changes meet there.
- **Push is compare-and-swap.** `sync` pulls first; a rejected push pulls and pushes again (three tries).
- **Pull merges.** Concurrent edits become conflicts (§6), not errors.
- **Automatic sync.** The daemon syncs after every tick when a remote is configured.
- **Remote records.** Which remotes each space has is Dialog's own record, per device: the upstreams of the space's `main`, and a contact named `<space>-<name>` for each. `remote rm` unsets the upstream. Two remotes of one space that hold the same repository are one Dialog contact with two addresses, tried in turn.
- **Remote types.** A location is one of:
  - a folder (a NAS or a Syncthing'd directory: the "gloves" default);
  - `s3://<bucket>?endpoint=<url>&region=<r>&path-style=true`, S3 or R2, with `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY` saved into the peer's sealed site secrets;
  - `ucan+https://<access service>`, where the delegation chain is the only credential.

  A bucket or a service has no place for the `dreams-remote` file or delegation files, so the joining device passes `--repository <did>` and `--delegation <file>` (the file `device add` writes beside the vault).
- **Folder sync is safe.** The spike warned against putting a live vault in Dropbox or iCloud. A Dialog *remote* is designed for "dumb" shared storage, because it uses blocks plus compare-and-swap. The live `dialog/` folder still must not be in Dropbox.
- **Stack.** Dialog's sync futures are deep in debug builds; the CLI runs commands on a 64 MiB thread.

### 12.3 Other people's vaults

**Publishing.** UCAN grants apply per repository, so "public notes" means a second repository, `public`:

```
dreams remote add origin /shared/alice-public --public
dreams publish notes/x.md          # copy the note's facts into `public`, then sync
dreams peer grant did:key:…        # leave a delegation for a reader in public's remote folders
```

A published note is a snapshot with the same entity id; `publish` again updates it.

**Following.** A followed vault is a replica in a local space `peer-<petname>`, pulled from the publisher's folder (the daemon keeps it fresh):

```
dreams peer add alice /shared/alice-public
```

**Petnames** are the names of the remotes of `peer-<petname>` spaces, recorded by Dialog per device, because the delegation that makes a replica readable is per device too.

**`dreams://` URIs:**

| URI | Resolves to |
|---|---|
| `dreams:///notes/x.md` | This vault, path `notes/x.md` |
| `dreams://alice/notes/x.md` | Petname `alice`, its replica, then the note whose `dreams.note/path` is `notes/x.md` |

`get` and `note get` take either. `query`, `describe` and `search` take an optional `vault` (a petname). A `[[dreams://alice/…]]` link in content becomes a `dreams.note/xlink` fact, not a dangling link.

Queries do **not** join across vaults. Each query runs against one repository. An agent that wants to relate Alice's notes to mine queries both and writes notes that link with `dreams://` URIs.

### 12.4 Gaps to state plainly

- **No encryption on remotes.** Dialog stores nodes unencrypted on remotes for now, and encryption is planned upstream. Until it lands, a remote must be storage the person trusts. `dreams remote add` says so.
- **Revocation is only as strong as the remote.** `device revoke <did>` and `peer revoke <did>` sign a revocation of the delegation this device issued and post it to each UCAN access service's `/revocations`, which refuses that delegation from then on. A folder or a bucket checks no delegations: anyone who can read it keeps reading. There, revoking removes the delegation file and says to move to a new remote.
- **Grants are whole-repository.** `peer grant` delegates the whole `public` repository, writes included; it narrows to reads once Dialog's read-only claims settle.
- **Search of a followed vault** uses its own index (`index-peer-<name>`), caught up from the replica on read: `search` with `vault`, `note search --peer`.

---

## 13. CLI

Global flags: `--vault` (env `DREAMS_VAULT`) and `--json`. `--actor` is gone; the session DID replaces it.

| Spike | Here |
|---|---|
| `init`, `restore-defaults`, `serve`, `mcp-json` | Same |
| `doc put/update/get/delete/list/search/history` | `note put/get/rm/list/search/history` |
| `doc conflicts/diff/resolve` | `note conflicts/diff/resolve` |
| `doc changes` | `changes --since` |
| — | `query <file|->` (notation), `describe [domain]`, `rule add/list/rm`, `doctor`, `reindex` |
| `import`/`export <dir>` | Same, plus `--domain` (§7) |
| `pull`/`sync <peer.db>` | `remote add/list/rm [--public]`, `pull`, `sync` |
| — | `peer add/list/rm/grant`, `publish`, `device id/add` |
| `task add/list/deploy/disable/rm/check/run/runs` | Same. `task add --when <query-file>` alongside `--tag`, `--glob` and `--type`; `--entry` and `--input` for a plugin runner. `task deploy` needs a terminal. |
| — | `plugin list`, `plugin check <plugin>`, `plugin deploy <plugin> [--env FILE]`, `plugin disable <plugin>`, `plugin invoke <plugin> [--entry E] [--input JSON\|-] [--dry-run] [--env FILE]`; `serve --env FILE`, `mcp-json --env FILE` (§10.7) |
| `runner …`, `feed …`, `tick`, `daemon […]` | Same |

---

## 14. Implementation shape

- **One crate, one binary.** Edition 2024.
- **Modules**, following the spike's split where it held up:

  | Module | Role |
  |---|---|
  | `cli` | Command-line interface |
  | `mcp` | MCP server |
  | `vault` | Open the repositories, sessions, the commit helper |
  | `note` | Markdown view, links, protected entities |
  | `concepts` | Built-in attributes and concepts |
  | `notation` | Parse, `find` expansion, describe |
  | `import`, `export` | §7 |
  | `search` | Tantivy |
  | `resolve`, `diff` | Ported from the spike |
  | `task`, `runner`, `daemon` | §10 |
  | `feed`, `skill`, `prompt`, `seed` | §11 |
  | `peer` | Petnames, remotes |

- **Dependencies:**
  - Dialog is git-only, not on crates.io. Every crate is pinned to one tag (`v0.4.0-rc.2`): `dialog-artifacts`, `dialog-capability`, `dialog-credentials`, `dialog-effects`, `dialog-peer`, `dialog-query`, `dialog-repository`, `dialog-storage`, `dialog-varsig`, `dialog-remote-fs` and `dialog-ucan-core`.
  - Opening a vault follows Dialog's tests, not its READMEs, which are stale:
    1. keys from a `CredentialStore` at the vault folder: `system`, `peer` and `custodian`;
    2. `Peer::new(..).at(..).space(..).with(storage).grant(Allowance::storage(..)).base(..)`;
    3. onboard an `account` vault once;
    4. one session per process.
  - Everything else: rmcp, clap, tokio, tantivy, html2feed, html2text, ureq, diffy, serde, serde_json, serde_yaml_ng, uuid, thiserror, tracing.
  - No SQLite and no `jsonschema`.
- **Async throughout.** Dialog's API is `.perform(&operator).await`. The spike's synchronous `Store` behind a `Mutex` becomes one `Vault` handle shared across tasks.
- **Multiple processes.** The CLI, the MCP server and the daemon may open the vault at the same time.
  - Dialog's filesystem branch head is a compare-and-swap under a PID lock with an atomic rename, which is safe across processes on one host.
  - A stale handle's commit is refused, and a busy lock fails at once rather than waiting.
  - dreams wraps every commit in refresh-and-retry with backoff. It re-applies the transaction on the new head, since assertions don't depend on a parent revision.
  - PID locks aren't safe on network filesystems, so the live `dialog/` folder must be on a local disk.

---

## 15. Risks and open questions

**Risks**

1. **Dialog churn.** It is experimental, with breaking changes every few days. Pin a git rev. These are the Dialog surfaces dreams depends on, which are the upgrade checklist:
   - attribute and concept derives
   - `DeductiveRuleDescriptor` serde
   - one-off rule evaluation (`query().with(rule)`)
   - claims selection
   - history scan
   - fs storage and its cross-process CAS
   - the fs, S3 and UCAN remotes
   - `EntityExt::of`, which is also a version's id: a change to its hash orphans every deployed version (§10.3)
   - picks

   `tests/dialog_smoke.rs` checks all of these except the remotes, which `tests/sync.rs` covers (fs only).
2. **Notation ergonomics for LLMs.** Formal notation is verbose. Mitigations: `describe` descriptors to paste, the `find` and `concept` shorthands, the `dialog` skill's worked examples, and errors that teach. Measure how often agents get queries wrong. If it's often, adopting Dialog's abbreviated notation is the next step, not a new language.
3. **Large text.** Content is stored inline, however long; nothing spills to assets. Plugin versions cap their modules at 1 MiB in all for that reason.
4. **`describe` cost.** Counting facts per attribute scans AEV. Cache the counts with the index and refresh them on the same catch-up.

**Open questions**

- Publish copies (§12.3). Should a published note link back to its source entity?
- Revisit history and search catch-up when Dialog's tree diff becomes public. Both are full scans today (§9).
- Should `dreams.note/by` hold the session DID, or the more stable peer DID plus a task entity? (§10.4)

---

## 16. Milestones

1. **Substrate.** Vault and local repositories, the note model, built-in concepts, `import`/`export`, Tantivy search, and the MCP tools `describe`, `get_concept`, `query`, `search`, `get`, `put`, `delete`, `transact`, `define_concept`, `define_rule`, `backlinks`, `neighbors` and `history`. Also the `dreams` skill with worked examples.
   - *Done when:* an imported vault can be explored by Claude Code over MCP using only `describe` and `query`.
2. **Dreaming.** Runners, tasks with query triggers, deploy confirmation, receipts and leases, the daemon, feeds, skills and prompts, conflicts and resolve.
   - *Done when:* the seeded brief and feed tasks run on the daemon, and a `when` query trigger fires on a dangling link.
3. **Multiplayer.** Remotes and `sync`, device add, petnames, `dreams://` resolution, `publish`.
   - *Done when:* two laptops sync through a folder remote, and one follows the other's `public` repository and links to a note in it.
