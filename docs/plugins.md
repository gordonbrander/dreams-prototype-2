# Plugins

This guide tells you how to add, deploy and write plugins. It also tells you how to ask an agent to write a plugin.

A **plugin** is sandboxed [Luau](https://luau.org) code in your vault. It is a folder with a `plugin.yaml` manifest and `.lua` files. The manifest lists the hosts, secrets and paths that the plugin can use. The plugin cannot do more than the manifest lists.

A plugin does not run until you deploy it. After the deploy, three callers can run it:

```
                       ┌─ a task, on its schedule   (dreams daemon)
plugin (deployed)  ◀───┼─ an agent, as MCP tools    (dreams serve)
                       └─ you, by hand              (dreams plugin invoke)
```

For the full reference, see [README § Plugins](../README.md#plugins) and SPEC §10.7.

## Adding plugins

A plugin is a folder of notes in the vault. You can add a plugin in three ways.

**From a folder on your disk.** The folder must keep the `plugins/<name>/` layout:

```
my-plugins/
  plugins/weather/plugin.yaml
  plugins/weather/main.lua
  plugins/weather/lib/parse.lua
```

1. Run `dreams import my-plugins`.

**From a pack.** A pack can contain plugins.

1. Run `dreams pack install <dir>`.

The pack puts each plugin at `packs/<pack>/plugins/<name>/`.

**From an agent.** An agent can write a plugin for you. See "Asking agents to write plugins".

To see all the plugins in your vault, run `dreams plugin list`. The `STATUS` column shows one of these values:

| Status | Meaning |
|---|---|
| `dormant` | You did not deploy the plugin on this device. |
| `deployed` | The plugin runs on this device. |
| `deployed (changed)` | Someone changed the plugin after the deploy. The deployed version continues to run. |
| `disabled` | You stopped the plugin on this device. |

## Enabling plugins (deploy)

To enable a plugin, you deploy it. The deploy freezes the manifest and the code as a version. Only this version runs.

### Check the plugin

1. Run `dreams plugin check plugins/weather`.
2. Make sure that the output is `ok`. If the output is an error, correct the plugin.
3. Run `dreams plugin invoke plugins/weather --entry forecast --dry-run --input '{"city": "Oslo"}'`.
4. Read the output. It shows `output`, `error`, `requests`, `writes` and `logs`.

A dry run writes nothing. It sends only `GET` and `HEAD` requests, and it lists the other requests. A dry run of a plugin that is not deployed sends no requests. Thus, before the deploy, the dry run of `weather` stops at `http.fetch` with this error: `no network in a dry run of a plugin that isn't deployed`.

### Set the secrets

A plugin can use secrets, for example an API key. The secrets are not in the vault, because the vault syncs and agents can read it. The secrets are in an env file.

1. Make the env file: `touch ~/.dreams.env && chmod 600 ~/.dreams.env`.
2. Add one line for each secret in the manifest: `echo 'WEATHER_API_KEY=…' >> ~/.dreams.env`.

Dreams puts a secret only in a request to the host that the manifest binds it to. The logs and the output show `$WEATHER_API_KEY`, not the value.

### Deploy the plugin

The deploy needs a person at a terminal. An agent cannot deploy a plugin.

1. Run `dreams plugin deploy plugins/weather --env ~/.dreams.env`.
2. Read the text that the deploy shows. Look for these lines:
   - `network:` shows the hosts that the plugin can send requests to.
   - `secrets:` shows each secret and its host.
   - `reads:` and `writes:` show the paths that the plugin can read and write.
   - `limits:` shows the timeout, the memory, the request count and the response size.
   - `WARNING:` shows if the plugin can read your vault and send requests. Then it could send what it reads to its hosts.
   - `missing secret:` shows a secret that is not in your env file.
   - `new since the deployed version:` shows the grants that a new version adds.
   - After `modules:`, the deploy shows all of the code.
3. If you agree, type `y`.

If someone changes the plugin, the change does not run. To run the change, deploy the plugin again.

To stop a plugin on this device, run `dreams plugin disable plugins/weather`.

### Run the plugin by hand

1. Run `dreams plugin invoke plugins/weather --entry forecast --input '{"city": "Oslo"}' --env ~/.dreams.env`.

`--entry` sets the tool to call. Without `--entry`, the command calls `main`. To see the logs and the requests, add `--json`.

### Run the plugin from a task

A task can run a plugin on a schedule.

1. Run this command:
   ```
   dreams task add tasks/weather.json --runner plugins/weather --every 1d --entry forecast --input '{"city": "Oslo"}'
   ```
2. Run `dreams task deploy tasks/weather.json`.
3. Make sure that the daemon has your env file: `dreams daemon install --env ~/.dreams.env`.

A task with `--when <query-file>` runs the plugin one time for each new row of the query. In `--input`, a string such as `"{title}"` gets the value of the `title` column of the row. If one row fails, the other rows continue. The next run tries only the rows that failed.

The receipt of each run shows each call: `→ main {input}`, the logs, and then `← {output}` or `✗ {error}`.

### Give the tools to your agents

`dreams serve` offers each tool of a deployed plugin as an MCP tool. The tool name is `<plugin>_<tool>`, for example `weather_forecast`.

WARNING: An agent that can read files outside a sandbox can read your env file. Give the env file only to agents in a sandbox, or only if you trust them with the secrets.

1. To give the tools their secrets, add the MCP server again with `--env`:
   ```
   claude mcp add-json -s user dreams "$(dreams mcp-json --env ~/.dreams.env)"
   ```

An agent that a task runs gets the env file of the daemon.

## Writing plugins

This section writes a `weather` plugin. The plugin gets a forecast from an API and saves it as a note.

### 1. Write the manifest

`plugins/weather/plugin.yaml`:

```yaml
_concept: plugin
name: weather
api: 1
hosts: [api.weather.example]
secrets:
  WEATHER_API_KEY: api.weather.example
write:
  allow: [weather/]
tools:
  forecast:
    description: Get the forecast for a city, and save it in weather/.
    input:
      type: object
      required: [city]
      properties:
        city: {type: string}
```

The fields:

| Field | Meaning |
|---|---|
| `name` | Lowercase letters, digits and `-`. The tools get this name as a prefix. |
| `api` | `1` |
| `hosts` | The hostnames that the plugin can send requests to. The requests use HTTPS only. |
| `secrets` | `NAME: host`. Dreams puts the value of `$NAME` only in a request to that host. |
| `read` | `all`, or `{allow: [prefix/], deny: [prefix/]}`. Without `read`, the plugin cannot read the vault. |
| `write` | `{allow: [prefix/], deny: [prefix/]}`. Without `write`, the plugin cannot write. It can never write in its own folder. |
| `limits` | `timeout` (`30s`), `memory` (`32MiB`), `requests` (`20`), `response` (`5MiB`) |
| `main` | Optional. The `description`, `input` and `output` schemas of the `main` entry. |
| `tools` | The tools. Each tool has a `description`, an `input` schema and an `output` schema. |

The schemas can use `type`, `properties`, `required`, `items`, `enum` and `additionalProperties` (`true` or `false`). Dreams checks the input before the plugin runs. Dreams checks the output after the plugin runs.

Ask for the smallest grants that the plugin needs. If a plugin does not need `read`, do not add it.

### 2. Write the code

`plugins/weather/main.lua`:

```lua
local http = require("@dreams/http")
local json = require("@dreams/json")
local vault = require("@dreams/vault")
local parse = require("lib/parse")

return {
  tools = {
    forecast = function(input, ctx)
      local res = http.fetch({
        url = "https://api.weather.example/forecast",
        query = { city = input.city },
        headers = { Authorization = "Bearer $WEATHER_API_KEY" },
      })
      if not res.ok then
        error("the weather API sent status " .. res.status)
      end
      local text = parse.summary(json.decode(res.body))
      vault.put("weather/" .. input.city .. ".md", { content = text })
      return { city = input.city, summary = text }
    end,
  },
}
```

`plugins/weather/lib/parse.lua`:

```lua
return {
  summary = function(data)
    return data.city .. ": " .. data.high .. "° / " .. data.low .. "°"
  end,
}
```

`main.lua` returns a table with a `main` function, a `tools` table, or both. Each function gets `input` and `ctx`. `ctx` has `caller` (`cli`, `agent` or `task`), `id` and `dry_run`.

`require("lib/parse")` loads `lib/parse.lua`. All paths start at the plugin folder.

### 3. Use the host modules

| Module | Functions |
|---|---|
| `@dreams/http` | `fetch{method, url, headers, query, json, body, timeout}` gives `{status, ok, headers, body}`. A status that is not 2xx does not stop the plugin. |
| `@dreams/vault` | `get(path, {concept})`, `list{prefix, tag, limit}`, `search(q, {prefix, tag, limit})`, `query(rule, limit)`, `put(path, doc)`, `delete(path)` |
| `@dreams/json` | `encode(v)`, `decode(s)`, `array(t)`, `null` |
| `@dreams/log` | `info(...)`, `warn(...)`. `print` is the same as `info`. |
| `@dreams/time` | `now()` (Unix ms), `parse(text)`, `format(ms)` |
| `@dreams/html` | `text(html)` |
| `@dreams/url` | `normalize(url)` |
| `@dreams/hash` | `sha256(s, enc)`, `hmac_sha256(key, s, enc)`. `enc` is `hex` or `base64`. |
| `@dreams/base64` | `encode(s)`, `decode(s)` |

`vault.put` writes the fields of a concept. `doc._concept` sets the concept. The default is `note`. `vault.query` needs `read: all`.

A plugin cannot use `os`, `io`, `debug` or `load`. It cannot follow a redirect. It cannot send a request to a private address. Each call has a timeout and a memory limit.

### 4. Know what stops a plugin

These actions stop the plugin:
- A request to a host that is not in `hosts`, or a request over plain HTTP.
- A secret that is not in `secrets`, or a secret for a different host.
- A path outside `read` or `write`, or a write in the plugin folder.
- A request count, a response size, a time or a memory size over the limit.

After one of these actions, all of the next host calls fail. Dreams discards the output, also if the plugin catches the error with `pcall`. Other errors, such as a `404` status, do not stop the plugin.

An error gives the file and the line, for example `lib/parse.lua:3: attempt to concatenate a nil value`.

### 5. Test the plugin

1. Import the folder: `dreams import my-plugins`.
2. Run `dreams plugin check plugins/weather`.
3. Run a dry run with `--dry-run`. See "Check the plugin".
4. Deploy the plugin. See "Deploy the plugin".
5. Run the plugin by hand with `--json`. Read `logs`, `requests` and `error`.

If a task runs the plugin, read its receipts: `dreams task runs tasks/weather.json`.

## Asking agents to write plugins

Each vault has the `plugins` skill. The skill tells agents how to write a plugin, test it, and ask you to deploy it.

Example prompts:
- "Write a plugin that saves my Readwise highlights to `readwise/` every day."
- "Make a tool that gets the weather for a city from the weather API. My key is in `WEATHER_API_KEY`."
- "Install the plugins in the `research` pack, and tell me what each one can do."

The agent does these steps:
1. It writes the files with `put`.
2. It runs `dreams plugin check` and a dry run.
3. It calls `deploy_plugin`.

Your MCP client asks you to confirm. If your client cannot ask, the agent gives you the `dreams plugin deploy` command.

WARNING: The agent cannot deploy the plugin. But the code that you deploy can use all of its grants. Read the deploy text before you agree.

Before you agree, do these checks:
1. Make sure that each host in `network:` is necessary.
2. If you see `WARNING:`, make sure that the plugin must read your vault and send requests.
3. Make sure that `writes:` has only the paths that the plugin must write.
4. For a new version, read the lines after `new since the deployed version:`.
5. Read the code. The deploy shows all of it.

If you do not agree, the agent can change the plugin and ask again.
