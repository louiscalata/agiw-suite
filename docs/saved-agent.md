# Saved agent command

`agiw-helper` sends one question to an agent saved on the OpenAI platform and prints its answer. The agent receives its saved instructions and your question. It gets no local files and no shell.

```sh
agiw-helper "Which Nisi version does this repository bundle?"
agiw-helper --check
```

`--check` runs every check below except the content check, prints the model a question would use, and sends no question.

## Configure

Copy `agiw/saved_agent.example.json` to `~/.config/agiw/saved_agent.json` and fill in your own values. `AGIW_SAVED_AGENT_CONFIG` names another path. Keep the filled-in file out of the repository.

| Field | Value |
| --- | --- |
| `agent_id` | The saved agent |
| `openai_project`, `openai_org` | The project and organization that own the agent |
| `repository` | The public GitHub repository the questions are about |
| `key` | `keychain:SERVICE` for a macOS Keychain item, or the path of a file with mode 0600 |

## What it checks

- The question passes the free-pool content check. Linear, Notion and Granola links, secrets and raw logs are refused before any request.
- GitHub reports the configured repository as public to a request without credentials. This does not check that the question's text is public.
- The saved agent uses `gpt-6.3-astra` or `gpt-6.2-astra`. When the key lists `gpt-6.3-astra`, a question first moves the saved agent to it.

## Spending

Each session carries an OpenAI spend limit of $1. OpenAI describes this limit as best effort, so a session can exceed it. The command also cancels a session when its reported tokens reach $1 at the published Astra rates. It does not choose which credits OpenAI uses. A project with a payment method or purchased credits can be charged.

The answer goes to stdout. The final event, model, session and estimated cost go to stderr. A cost that OpenAI has not reported is `unknown`. The exit status is 0 only for a completed turn with an answer.
