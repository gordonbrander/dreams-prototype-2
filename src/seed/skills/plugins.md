---
_concept: skill
name: plugins
description: "Install, deploy and create Dreams plugins: sandboxed Luau code that calls APIs and reads or writes the vault. Tasks run plugins, and agents get their tools. Use when the user wants a plugin installed or deployed, an API integration, a custom tool, or a scheduled job that an agent or a webhook cannot do well."
---
# Plugins

A plugin is sandboxed Luau code in the vault. It is a folder with a `plugin.yaml` manifest and `.lua` files. The manifest lists all that the plugin can do. The plugin cannot do more.

A plugin does not run until the user deploys it. You cannot deploy a plugin. You can write a plugin, test it, and ask the user to deploy it.

After the deploy, three callers can run the plugin:
- A task runs it on a schedule.
- An agent calls its tools over MCP. Each tool has the name `<plugin>_<tool>`.
- The user runs it with `dreams plugin invoke`.

## Install a plugin

1. To find the plugins in the vault, call `search` with no `q` and `prefix` set to `plugins/`. Do this again with `prefix` set to `packs/`.
2. To add a plugin, write its files with `put`. See "Create a plugin".
3. If the plugin is in a pack, give the user this command: `dreams pack install <dir>`. You cannot install a pack.

A pack puts its plugins at `packs/<pack>/plugins/<name>/`.

## Deploy a plugin

The user must deploy a plugin before it runs. The deploy shows the user the grants, the limits and all of the code.

1. Tell the user what they will see. Name the hosts, the secrets, and the paths that the plugin reads and writes.
2. Call `deploy_plugin` with the plugin folder, for example `plugins/weather`.
3. If your client cannot ask the user, give the user this command: `dreams plugin deploy plugins/weather --env ~/.dreams.env`.
4. If the plugin has secrets, tell the user to add one line for each secret to `~/.dreams.env`. The format is `NAME=value`.
5. If agents must use the plugin tools, give the user this command: `claude mcp add-json dreams "$(dreams mcp-json --env ~/.dreams.env)"`.

An edit to a plugin does not run until the user deploys it again. Only the user can stop a plugin, with `dreams plugin disable <folder>`.

### Run a plugin from a task

1. Write a task with `put` and the `task` concept.
2. Set `runner` to the path of the manifest, for example `plugins/weather/plugin.yaml`.
3. Set `input` to a JSON object. A string such as `"{title}"` gets the value of the `title` column from each new row of the `when` query.
4. If the task must call a tool and not `main`, set `entry` to the tool name.
5. Call `deploy_task`.

With `when`, the task runs the plugin one time for each new row. If one row fails, the other rows continue. The next run tries only the rows that failed.

## Create a plugin

Use a plugin when the job calls an API and an agent is too slow or too costly. If the job sends only one request for each row, use a webhook. If the job must think, use an agent task.

Write each file with `put`. Set `concept` to `note`, `path` to the file path, and `content` to the text of the file.

### Example

This plugin saves items from an API as notes. The `main` entry saves an item that it gets as input. The `lookup` tool gets an item from the API, and then saves it.

`plugins/example/plugin.yaml`:

```yaml
_concept: plugin
name: example
api: 1
hosts: [api.example.com]
secrets:
  EXAMPLE_API_KEY: api.example.com
write:
  allow: [example/]
main:
  description: Save an item as a note in example/.
  input:
    type: object
    required: [id, title]
    properties:
      id: {type: string}
      title: {type: string}
      body: {type: string}
tools:
  lookup:
    description: Get an item from the Example API, and save it as a note in example/.
    input:
      type: object
      required: [id]
      properties:
        id: {type: string}
```

`plugins/example/main.lua`:

```lua
local http = require("@dreams/http")
local json = require("@dreams/json")
local vault = require("@dreams/vault")

-- Save one item as a note. The two entries use this function.
local function save(item)
  local path = "example/" .. item.id .. ".md"
  vault.put(path, { title = item.title, content = item.body or "" })
  return { path = path }
end

return {
  main = function(input, ctx)
    return save(input)
  end,
  tools = {
    lookup = function(input, ctx)
      local res = http.fetch({
        url = "https://api.example.com/items/" .. input.id,
        headers = { Authorization = "Bearer $EXAMPLE_API_KEY" },
      })
      if not res.ok then
        error("the Example API sent status " .. res.status)
      end
      return save(json.decode(res.body))
    end,
  },
}
```

### The manifest

- `name`: lowercase letters, digits and `-`. Two deployed plugins cannot have the same name.
- `api`: `1`.
- `hosts`: the hostnames that the plugin can send requests to. The requests use HTTPS only.
- `secrets`: `NAME: host`. The plugin writes `$NAME` in a URL or a header. Dreams puts the value there only for a request to that host.
- `read`: `all`, or `{allow: [prefix/], deny: [prefix/]}`. Without `read`, the plugin cannot read the vault.
- `write`: `{allow: [prefix/], deny: [prefix/]}`. Without `write`, the plugin cannot write. It can never write in its own folder.
- `main` and `tools`: each has a `description`, an `input` schema and an `output` schema. Each tool becomes an MCP tool.
- `limits`: `timeout` (default `30s`), `memory` (default `32MiB`), `requests` (default `20`), `response` (default `5MiB`).

The schemas can use `type`, `properties`, `required`, `items`, `enum` and `additionalProperties` (`true` or `false`).

Ask for the smallest grants that the job needs. Give `write` only the prefixes that the plugin writes.

If a plugin has `read` and `hosts`, the user sees a warning. The plugin could send what it reads to the hosts. Do not use the two together if the job does not need them.

### The code

`main.lua` returns a table. The table has a `main` function, a `tools` table of functions, or both. Each function gets `input` and `ctx`. `ctx` has `caller` (`cli`, `agent` or `task`), `id` and `dry_run`.

`require("lib/x")` loads `lib/x.lua` from the plugin folder. All paths start at the plugin folder.

The host modules:

| Module | Functions |
|---|---|
| `@dreams/http` | `fetch{method, url, headers, query, json, body, timeout}` gives `{status, ok, headers, body}`. A status that is not 2xx does not stop the plugin. |
| `@dreams/vault` | `get(path)`, `list{prefix, tag, limit}`, `search(q, {prefix, tag, limit})`, `query(rule, limit)`, `put(path, doc)`, `delete(path)` |
| `@dreams/json` | `encode(v)`, `decode(s)`, `array(t)`, `null` |
| `@dreams/log` | `info(...)`, `warn(...)`. `print` is the same as `info`. |
| `@dreams/time` | `now()` (Unix ms), `parse(text)`, `format(ms)` |
| `@dreams/html` | `text(html)` |
| `@dreams/url` | `normalize(url)` |
| `@dreams/hash` | `sha256(s, enc)`, `hmac_sha256(key, s, enc)`. `enc` is `hex` or `base64`. |
| `@dreams/base64` | `encode(s)`, `decode(s)` |

`vault.put` writes the fields of a concept. `doc._concept` sets the concept. The default is `note`. `vault.query` needs `read: all`.

A plugin cannot use `os`, `io`, `debug` or `load`. It cannot follow a redirect. It cannot send a request to a private address.

### What stops a plugin

These actions stop the plugin:
- A request to a host that is not in `hosts`.
- A secret that is not in `secrets`, or a secret for a different host.
- A path outside `read` or `write`, or a write in its own folder.
- A request count, a response size, a time or a memory size over the limit.

After one of these actions, the plugin gets an error, and all of its next host calls fail. Dreams discards the output, also if the plugin catches the error with `pcall`.

An error gives the file and the line, for example `lib/x.lua:12: message`.

### Test a plugin

1. Run `dreams plugin check plugins/example`. It shows `ok` or the first error.
2. Run `dreams plugin invoke plugins/example --dry-run --input '{"id": "1", "title": "One"}'`.
3. Read `writes` in the output. A dry run writes nothing. It only lists the writes.
4. Read `logs` and `error` in the output.

A dry run of a plugin that is not deployed has no network. To test the code that reads a response, put a sample response in `input`. Then send that text to the same function that reads `res.body`.

When the tests pass, ask the user to deploy the plugin. See "Deploy a plugin".
