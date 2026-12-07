# Notifications over webhooks

This guide sets up notifications from your vault to Slack, Discord, Telegram or ntfy.sh. Each takes a few minutes.

A **notification** is an ordinary note tagged `notification`. You can write one, or an agent can, for example when a feed brings news worth interrupting you for. A task watches for new notifications. For each one it sends an HTTP request through a **webhook**: a note that describes the request. No agent runs to deliver it.

```
notification note  →  task (its `when` query sees a new row)  →  webhook  →  Slack / Discord / Telegram / ntfy
```

For how webhooks work in general (placeholders, versions, receipts), see [README § Webhooks](../README.md#webhooks) and SPEC §10.1.

## Shared setup

Do this once, whichever services you use.

### An env file for secrets

Webhook URLs and bot tokens are credentials, so they never go in the vault: the vault syncs, and agents can read it. Put them in a file only you can read, in dotenv format (`NAME=value` lines):

```
touch ~/.dreams.env && chmod 600 ~/.dreams.env
```

A webhook names a secret as `$NAME` in its URL or headers. Dreams fills the value in when it sends the request. The deploy prompt and the receipts show only the name. Agents never see the file.

### The trigger query

Save this as `notifications.when.json`. It finds every note tagged `notification`, with its path and title:

```json
{"find": ["note", "path", "title"], "when": [
  {"assert": {"with": {"is": {"the": "dreams.note/tag", "as": "text:", "pick": "all:"}}},
   "where": {"this": {"?": {"name": "note"}}, "is": "notification"}},
  {"assert": {"with": {"is": {"the": "dreams.note/path", "as": "text:"}}},
   "where": {"this": {"?": {"name": "note"}}, "is": {"?": {"name": "path"}}}},
  {"assert": {"with": {"is": {"the": "dreams.note/title", "as": "text:"}}},
   "where": {"this": {"?": {"name": "note"}}, "is": {"?": {"name": "title"}}}}
]}
```

Each column in `find` becomes a placeholder for the webhook's body: `{path}` and `{title}`. Each new row sends one request. Because `title` is a column, **a notification needs a title** to be sent. (`task add --tag notification` writes a similar query, but its rows have no `title`.)

### Writing a notification

```
cat > note.md <<'EOF'
---
title: New preprint on sleep and memory
tags: [notification]
---
Worth reading today.
EOF
dreams note put notifications/sleep-preprint.md note.md
```

Agents do the same thing over MCP: `put` with a `title` and the tag `notification`.

## Slack

1. **Get the webhook URL.** Create a Slack app at api.slack.com/apps. Turn on *Incoming Webhooks*, choose *Add New Webhook to Workspace*, and pick a channel. Then save the URL it gives you:
   ```
   echo 'SLACK_WEBHOOK_URL=https://hooks.slack.com/services/…' >> ~/.dreams.env
   ```
2. **Write the webhook** as `slack.json`, then `dreams note put webhooks/slack.json slack.json`:
   ```json
   {
     "_concept": "webhook",
     "title": "Slack notifications",
     "url": "$SLACK_WEBHOOK_URL",
     "body": {"text": "*{title}*\n{path}"}
   }
   ```
3. **Write the task:**
   ```
   dreams task add tasks/notify-slack.json --runner webhooks/slack.json --every 1m --when notifications.when.json
   ```
4. **Watch out for Slack markup.** Slack reads `<…>` and `&` in text as markup. A title containing `<!channel>` would ping the whole channel. Titles come from your notes and your agents, and an agent's title may quote a feed, so keep that in mind if a channel is shared.

## Discord

1. **Get the webhook URL.** In the channel's settings, open *Integrations → Webhooks → New Webhook*, then *Copy Webhook URL*:
   ```
   echo 'DISCORD_WEBHOOK_URL=https://discord.com/api/webhooks/…' >> ~/.dreams.env
   ```
2. **Write the webhook** as `discord.json`, then `dreams note put webhooks/discord.json discord.json`:
   ```json
   {
     "_concept": "webhook",
     "title": "Discord notifications",
     "url": "$DISCORD_WEBHOOK_URL",
     "body": {"content": "**{title}**\n{path}", "allowed_mentions": {"parse": []}}
   }
   ```
   `allowed_mentions` with an empty `parse` list means an `@everyone` in a title pings no one.
3. **Write the task:**
   ```
   dreams task add tasks/notify-discord.json --runner webhooks/discord.json --every 1m --when notifications.when.json
   ```
4. **Discord answers `204 No Content`.** That's success: any 2xx is.

## Telegram

1. **Make a bot.** Message @BotFather in Telegram, send `/newbot`, and follow the steps. It gives you a token:
   ```
   echo 'TELEGRAM_BOT_TOKEN=123456:ABC…' >> ~/.dreams.env
   ```
2. **Find your chat id.** Send your bot any message, then:
   ```
   curl -s "https://api.telegram.org/bot<token>/getUpdates"
   ```
   The id is at `result[0].message.chat.id`. It isn't a credential, so it can go in the vault.
3. **Write the webhook** as `telegram.json`, then `dreams note put webhooks/telegram.json telegram.json`:
   ```json
   {
     "_concept": "webhook",
     "title": "Telegram notifications",
     "url": "https://api.telegram.org/bot$TELEGRAM_BOT_TOKEN/sendMessage",
     "body": {"chat_id": "<your chat id>", "text": "{title}\n{path}"}
   }
   ```
   `$TELEGRAM_BOT_TOKEN` ends at the `/`, so the rest of the URL stays as written.
4. **Write the task:**
   ```
   dreams task add tasks/notify-telegram.json --runner webhooks/telegram.json --every 1m --when notifications.when.json
   ```
5. **Leave out `parse_mode`.** Without it, Telegram shows the text as it is, so nothing in a title is read as markup. A `400` usually means a wrong `chat_id`, or that you haven't messaged the bot yet.

## ntfy.sh

[ntfy](https://ntfy.sh) pushes to its phone and desktop apps. No account is needed.

1. **Pick a topic.** On ntfy.sh, an open topic's name is its only protection: anyone who knows it can read it. Pick a long random name, for example `dreams-` followed by a few random words, and subscribe to it in the ntfy app. If you reserve a topic with an ntfy account, or run your own server with access control, also save a token:
   ```
   echo 'NTFY_TOKEN=tk_…' >> ~/.dreams.env
   ```
2. **Write the webhook** as `ntfy.json`, then `dreams note put webhooks/ntfy.json ntfy.json`:
   ```json
   {
     "_concept": "webhook",
     "title": "ntfy notifications",
     "url": "https://ntfy.sh",
     "body": {"topic": "<your topic>", "title": "{title}", "message": "{path}"}
   }
   ```
   For a protected topic, add `"header": {"Authorization": "Bearer $NTFY_TOKEN"}`. For your own server, change `url`.
3. **Write the task:**
   ```
   dreams task add tasks/notify-ntfy.json --runner webhooks/ntfy.json --every 1m --when notifications.when.json
   ```
4. **Post JSON to the server's root**, as above, not to `https://ntfy.sh/<topic>`. Sent to a topic URL, the JSON arrives as the message text. The topic name is stored in the vault, so on an open topic, anyone who can read the vault can read your notifications.

## Deploy and test

A task runs only after you deploy it on this device:

```
dreams task deploy tasks/notify-slack.json
```

The deploy shows exactly what will be sent, with secrets by name: `request: POST $SLACK_WEBHOOK_URL` and the body template. Notifications that already exist count as seen at the deploy, so old ones aren't sent.

Start the daemon with your env file. Its path goes in the launchd or systemd service, not its values. The file is read at each run, so you can edit it without restarting:

```
dreams daemon install --env ~/.dreams.env
```

To test without waiting, write a notification (see [Writing a notification](#writing-a-notification)). Then ask for a run, run one pass of the scheduler by hand, and read the receipt:

```
dreams task run tasks/notify-slack.json
dreams tick --env ~/.dreams.env
dreams task runs tasks/notify-slack.json
```

The receipt's content has one line per request, then the service's answer, for example `POST $SLACK_WEBHOOK_URL → 200`. Don't use `task run --now` for this: it skips the `when` query, so it has no new notifications to send.

## When sending fails

A network error or a non-2xx answer fails the run. The receipt's `error` says why. The task doesn't count those notifications as seen, so the next run, a minute later with `--every 1m`, sends them again. After three failures in a row it gives up: that receipt is tagged `dead-letter` and lists what wasn't sent.

```
dreams note list --tag dead-letter
```

Common causes:

- `$SLACK_WEBHOOK_URL is not set; add it to the env file`: the name is misspelled, or the daemon wasn't installed with `--env`.
- `404` from Slack or Discord: the webhook was deleted. Make a new one and update the env file.
- `400` from Telegram: a wrong `chat_id`, or you haven't messaged the bot.
- `401` or `403` from ntfy: the topic is reserved, and the token is missing or wrong.

## More than one channel

Write one task for each webhook, all with the same `notifications.when.json`. Each task keeps track of what it has sent, so a Slack outage doesn't hold up Discord, and each retries on its own.
