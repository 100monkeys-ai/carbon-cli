---
title: Authentication and configuration
description: Sign in through the browser with OAuth, or use a token; where carbon keeps either; and profiles, one per agent, each with its own server, workspace, instance and sign-in.
---

## Sign in

```sh
carbon auth login                                     # opens your browser; approve, and you are signed in
carbon auth status --check                            # how you are signed in (never a token), and both versions
carbon auth logout                                    # revokes the sign-in and forgets it
```

`carbon auth login` signs in through your browser with OAuth (carbon-scm
ADR-0008): no token to create or copy. It finds the server's authorization
server from its OAuth metadata, registers itself, opens the consent page, and
takes the answer on a one-time `http://127.0.0.1:<port>/callback` listener,
with PKCE. The sign-in is kept in the OS keychain (Secret Service on Linux,
Keychain on macOS, Credential Manager on Windows), one entry per server URL
and profile (see [Profiles](#profiles)), and renews itself: an access token lasts an hour and is refreshed before it
runs out; the refresh lasts 30 days. `--no-browser` prints the URL instead of
opening it.

The consent page asks what the sign-in is for, and carbon suggests the answer:
`--note <text>` (1 to 120 characters), or by default `carbon CLI on <host>,
<date>`, with this machine's name and today's date in UTC. You can change it on
the consent page. The note names the sign-in under Settings, OAuth connections,
which is where you revoke it. The browser must run on the same machine, because the redirect
comes back to `127.0.0.1`; over SSH, use a token.

### Profiles

A profile is a name with its own server, workspace and instance in the config
file, and its own sign-in in the OS keychain (carbon-scm ADR-0011). Several
agents on one machine each get their own profile: none signs in over another,
and none acts in another's workspace. A name is 1 to 32 lowercase letters,
digits and dashes.

```sh
# one profile per agent, each with its own workspace and sign-in
carbon -w <workspace-uuid> config profiles create agent-a
carbon --profile agent-a auth login
carbon -w <other-workspace-uuid> config profiles create agent-b
carbon --profile agent-b auth login

# a release profile, apart from the daily one: the admin role and scm_release
carbon config profiles create release
carbon --profile release auth login
carbon --profile release archive publish --cut api-docs repos/carbon-cli

carbon auth list                                   # every profile and how it is signed in, never a token
carbon config profiles list                        # the profiles and their settings, the active one marked
carbon config profiles activate agent-a            # used when no --profile or CARBON_PROFILE names one
carbon config profiles delete agent-b              # signs it out and removes it
```

The profile a command acts as is, first to last: `--profile`, then
`CARBON_PROFILE`, then the config's active profile, then `default`. Each
setting is, first to last: its flag (`--server`, `--workspace`, `--instance`),
its environment variable, the profile's own value, then the built-in default
(the server only). **A named profile never reads the default profile's
settings.** A profile that was never made is refused before any request;
`config profiles create <name>` and `--profile <name> auth login` make one.
`config profiles create` records only the `--server`, `--workspace` and
`--instance` given on its command line, never those from the environment.

Today's config file and sign-in are the profile `default`: nothing moves.
Each profile signs in, renews and signs out on its own; `auth status` names the
profile in use. The keychain account of a named profile is the server URL
followed by `#profile=<name>`.

### Grant-backed profiles

A seat grant (Carbon Forge ADR-0227) lets an agent act in a seat you set up
under Settings › Agent grants, with tokens that expire, without holding your
sign-in. A grant-backed profile names the grant and holds no credential of its
own: on each use it exchanges your credential for a token under the grant
(`tokens.exchange`), and acts with that token.

```sh
carbon -w <workspace-uuid> config profiles create worker-5 --grant <grant-uuid>
carbon --profile worker-5 lane list                 # exchanges, then acts as the seat
carbon -w <workspace-uuid> config profiles create worker-6 --grant <grant-uuid> --via me
```

The credential it exchanges with is found as any is: `--token-stdin`, then
`CARBON_TOKEN`, then the keychain sign-in of its **via** profile, `default`
unless `--via` names another. The via profile signs in as usual (`carbon
--profile default auth login`); `auth login` on a grant-backed profile is
refused. A via profile cannot itself be grant-backed, and cannot be deleted
while a grant-backed profile names it.

Each exchange opens a session on the grant's seat, labelled with the
profile's name. An exchange that answers no session is refused and its token
is not kept: nothing runs unseated under a seat grant. `carbon --profile
worker-5 auth status --check` names the seat and session the profile holds. It records the client (`carbon <version>`), and the harness and
model the agent runs when `CARBON_HARNESS` and `CARBON_MODEL` name them, for
example `CARBON_HARNESS=claude-code CARBON_MODEL=claude-opus-5-5`.

Agents that share one grant-backed profile each act in their own session with
`--session <name>` or `CARBON_SESSION=<name>`: the exchange is labelled
`<profile>/<name>`, for example `worker-5/w-renew`, so each agent holds its own
token and its own session on the seat, up to the seat's session cap, and its
acts, its rate limit and its history are its own. A name is 1 to 31 lowercase
letters, digits and dashes. An exchange past the seat's session cap stops with
the server's sentence naming the cap. `auth status` names the label.

The exchanged token is kept in the OS keychain, under the profile's account
followed by `#exchanged`, or by `#session=<name>#exchanged` for a named session, with its expiry and the grant it was exchanged
under; it is used until one to five minutes before its end, a time drawn for
each token so that profiles do not all exchange at once, while the profile
still names that grant, and exchanged again otherwise. Nothing renews it: there
is no refresh token. It ends no later than the credential it was exchanged
with, so a via sign-in with six minutes or less left is renewed first; a token
that an exchange could not make longer is used to its end. Processes that share
a profile exchange once, the others waiting for it, up to three minutes. A
token that could not be kept is said on stderr: each call would open a new
session. A held token the server refuses is dropped and exchanged for
once. `auth logout` on a grant-backed profile drops the held token (with
`--session`, that session's only; without it, every session's the profile
holds) and leaves the via profile signed in.

A refused exchange stops the command and names the grant: it was revoked, has
expired, or is not yours on that server. `carbon` never falls back to acting
with your own credential. Set another grant with `carbon --profile worker-5
config set grant <grant-uuid>`. `carbon exec` under a grant-backed profile
hands the child the exchanged token as `CARBON_TOKEN` and no `CARBON_PROFILE`,
so a `carbon` run there acts with that token as it is.

#### Asking for a grant from the command line

Seat grants and the proposals that ask for one are Carbon Forge's own tools,
not part of the Carbon MCP API, so `carbon` has no command for them. Make the
grant in Settings › Agent grants, or ask for it with Carbon Forge's extension,
`carbon forge grant request` (see [Extensions](extensions.md)), then create the
grant-backed profile with `carbon config profiles create <name> --grant <uuid>`.

### Spawning a child

A grant whose holder allows spawning (Settings › Agent grants: "Spawn
children", with the most live at once) lets a session under it start
**children**: each one a child seat under the session's seat and a child token
narrowed from the session's (Carbon Forge ADR-0234). `carbon spawn` runs a
harness command as a child:

```sh
carbon --profile coord spawn --seat worker-a -- claude
carbon --profile coord spawn --seat worker-b --tools lanes.get,lanes.create,trees.apply_patch \
  --reach <workspace-uuid>:apps/web:fix/login -- codex
```

Under a grant-backed profile, it mints the child (`tokens.spawn`), makes a
directory of the child's own (mode 0700), and writes there a CLI config whose
one profile is the child's and an MCP client config (`.mcp.json`). It runs the
command with `CARBON_PROFILE`, `CARBON_CONFIG`, `CARBON_MCP_CONFIG`,
`CARBON_USAGE_FILE`, `CARBON_SEAT`, `CARBON_SERVER` and `CARBON_WORKSPACE` in
its environment, and no `CARBON_TOKEN`. When the command exits, it ends the child
(`tokens.end_spawn`: its seat retired, its token revoked) and removes the
directory. Its exit code is the command's.

While the command runs, `carbon spawn` is the child's **token broker**. It
holds the child's token, answers it on a Unix socket in the child's directory
(`broker.sock`, mode 0600), and renews it through `tokens.spawn` with `renew`
before it expires, in the later half of its life and at least five minutes
before its end. A renewed token keeps the child's seat, session, history and
claims; the old one is revoked. When the session's own token nears its end,
`carbon` exchanges it again first. That is a handover to a new session of the
same seat, which the child carries over to, so a child is not held to any one
token's life. `carbon` also renews both seats' leases every five minutes.

The child's token is in no environment variable and no file:

- The child's CLI profile is **broker-backed**. It names the socket, and every
  `carbon` call under it asks the socket for the current token. `carbon exec`
  and `auth login` are refused under it.
- The child's `.mcp.json` names one stdio MCP server, `carbon --profile <child>
  mcp proxy`. It forwards each message to the Carbon MCP endpoint with the
  broker's current token, so no harness holds the secret.
- When the broker exits, the socket goes, and every call the child makes fails
  closed, naming the broker. No other credential is ever tried.

This is how "the MCP config holds only the child's own token" is met: the
config reaches the child's own token through its broker, and no other
credential, yours or the session's, is written or passed anywhere the child
reads. `carbon spawn` never prints a secret, `--debug` included.

`carbon spawn` cannot see what a harness spends. A harness that exposes its
figures, or a hook of it, appends them to the file `CARBON_USAGE_FILE` names, one
JSON object a line, as `sessions.report_usage` takes it:

```sh
echo '{"input_tokens":1200,"output_tokens":300}' >> "$CARBON_USAGE_FILE"
```

Each line is what was used since the line before. `carbon` reports it as the
child's own session every five minutes and when the command ends, and says which
lines it skipped. It makes the file before the command runs and reads that file
only, so append to it; a file put in its place is not read. A child whose `--tools` leave out `sessions.report_usage` is
refused each report.

## One program for all agents of a harness

A harness starts one MCP server for all its agents. `carbon mcp proxy --agents`
gives each of them a session of its own on a seat, so that the record shows who
did what:

- The main agent works under `--main`, helper agents under `--helpers` or, by
  type, under `--helper-types`. Each is a profile with a seat grant. A profile
  without one is refused: an agent never acts as you. With one profile, every
  helper has its own session on the same seat, up to the seat's cap.
- An agent can also name its seat itself: with `seat`, the name of a profile, in
  its first call of the tool that `--first` names. So one chat can start agents
  on several seats, by naming the seat in what it tells each of them. Without a
  profile of that name the call is refused. An agent keeps the seat it has, and
  the main agent takes no other. After a restart of this program a helper names
  its seat again and gets its own session back.
- Your sign-in is exchanged for a token for each agent. The tokens are held in
  this program's memory and are written nowhere.
- Told to stop, the program ends the sessions it opened, with the server's tool
  that `--release <tool>` names. One that was killed leaves them open; the next
  program for the same profile then goes by its name, and the server hands them
  over. Of a run only its name is kept, in an empty file in `carbon`'s cache.
- With `--release`, a helper's session also ends when a hook reports that the
  helper has finished, after the last of its calls. Its place on the seat is free
  at once. A helper that is only silent keeps its session. One that goes on after
  its end gets a session again, on the same seat, and has to call the tool of
  `--first` again before anything else. Where no hook reports the end, the session
  stays until the program or its lease ends.
- A harness may start the next program before the old one is gone. Where a seat
  is full, the program asks again for up to three seconds. If the old one has
  ended by then, each agent gets its own session back. The session of a program
  that still runs, or of another agent, is never taken. A new helper on a seat
  that a killed program's helper filled waits until that session's lease ends.
- With `--release`, a program whose tools were only listed gives the seat back.
  The main agent's first call opens a session again. It also lets go of the name
  it goes by. So a second program that the harness started and does not use
  keeps nobody out, and no helper from its session.
- When a seat stays full, the refusal gives the whole command with which a
  person ends the session that is open. It tells agents not to run it. Use it
  only when nothing works in that session any more.
- A hook of the harness says which agent makes each call, by the call's id. A
  call without an id, or one no hook named, is refused. What an agent writes
  about its own name is not read.
- `--first <tool>` holds an agent's calls until it has called that tool in the
  workspace, and again after its context was compacted. The program never calls
  it, and never answers a notice, in the agent's place.
- An agent that calls that tool again in a workspace, for example because the
  server asks for it, is given every text whole. Much of the answer is the same
  in every workspace, though. So an agent that goes from one workspace to the
  next is spared a long text that the answer for another one gave it in the last
  ten minutes. Three fixed lists are given once, and again when they change: the
  workspaces in reach, the kinds of resources and how each act is done. With
  `whole` the agent gets everything, and after a compaction nothing counts as
  given. The program goes by what it gave the agent, never by what the agent says
  it has read.
- Where the server's tools can't be had, for example because a profile has no
  seat, the harness still gets the tool of `--first`. It says what is missing,
  and so does every call. Once the tools can be had, the harness is told. Where
  the seat was full, or busy opening other sessions, the program looks by itself
  whether it still is, at first after five seconds and later once a minute.
- An agent's call waits for its turn on a busy seat, as under
  [Rate limits](#rate-limits). The harness's question for the tools does not
  wait, because a harness may give a program up that takes long to answer it.
- A release of the server may change its tools while the program runs. The program
  asks for the list again when an agent calls and the list is ten minutes old, and
  at once when the server refuses an argument or says that a tool has changed. If
  such a look finds nothing new, the next refusal within a minute starts none. The
  harness is told only when the list did change. No agent loses its session or
  has to begin again.
- A harness shows all its agents one list of tools: that of the main agent's seat.
  An agent on a seat whose grant leaves out one of them is refused when it calls
  that tool. The refusal names the tool, the agent's profile and its grant, so that
  the person who made the grant can add the tool. With `--first`, such an agent is
  also told before it starts work: the first answer of that tool names the tools of
  the list that its seat leaves out, and so does the first one after a compaction
  and each one with `whole`. A tool that only a helper's seat
  has is in no list, so give the main agent's seat every tool that a helper needs.
- Where the server lists a short answer for a tool, agents get it without asking:
  this program sets the tool's argument `answer` to `short`. An agent that needs
  the rest sets it to `whole`. A server that lists none is called as before.
- An answer of more than 8 MB is not passed on. Claude Code ends the connection
  of all its agents over a message of more than 16 MB. The call is answered with
  a sentence that says so, and with the notices that came beside the long text.
  All other calls go on. The server has answered by then, so what the call
  changes may be done.
- **Helpers can be made to work only from items,** with `--work-from-items true`.
  It is off without that option, and holds as long as the program runs. A helper
  of a type that `--start` names then starts only with that option's text, with
  its seat and its item filled in. The other fields of the start say nothing of
  their own: its description is the seat or the item, and its name the seat. The
  item has to be open and assigned to the seat; where the server does not say so
  within 50 seconds, or the turn in which the start was made is over by then, the
  start is refused. A helper starts others of these types only once it works
  itself and has a session, and only on seats under its own; the main agent
  starts one on any seat that has a profile. The helper names both in its first
  call, and the item then shows as what its session works from. An agent
  is sent only the text of `--message`. A helper of another type still starts,
  and gets no answer. A workflow is refused.
- A hook of the harness asks this program before each start, message and
  workflow, and others say when a helper begins to run, which helper came of a
  start, that a start failed or was denied, and when an agent's turn ends. Each
  start that was let through serves one helper: the one the harness reports for
  it and, until it does, the first of its type that begins to run after it. The
  helper has to name the seat and item of its start. A start is counted by the
  id of its call, once. One that failed or was denied serves none, and neither
  does one that was not reported when the turn it was made in ends. Any other
  helper can only make its first call. This program keeps the starts
  in memory, so after its restart helpers have to be started anew. A helper is
  known by its id, also after you cleared the main agent's context.
- A type of helper is known by the letters and digits of its name, with or
  without the plugin's. A type of your own with the same short name, such as
  `worker` beside `carbon:worker`, can't be told from the plugin's and is held
  like it. The profile of a worker's seat has to name its workspace, and so has
  that of any seat on which a helper starts another.
- While either setting holds messages back, no helper of any type may have the
  name `main` or another agent's id. A start then begins a new helper, and never
  goes on with one that ran before: that one goes on when it is sent the text of
  `--message`, unless its start is over. Where the main agent's profile has no
  seat, nobody gets an answer, and nothing is refused here.
- **Whether a helper may write to the agent that started it** is a setting of
  its own, `--write-to-starter`. It is allowed without that option, and holds
  whatever the other setting is. A hook after each start tells this program
  which agent started which helper, by the harness's ids. Any other message goes
  by the setting above. The helper reads beside the answer of `--first` how that
  agent is named. Where it is not allowed, a message to a name is refused too,
  because it could be that agent's. The starter is not known of a helper in the
  foreground, which has no need to write up: what it says last goes to that
  agent. It is not known either where two agents were reported. Then a helper
  is refused its own words with `--work-from-items true`, and nothing without.
- The text of `--message` goes through whatever the two settings are.
- The item is set by the agent that started the helper: the server lets only a
  seat above another one set what its sessions work from. So a helper on the
  same seat as the agent that started it can't have an item.
- With each call of an agent the program tells the server that a short answer is
  understood. A server may then answer short what is very long. Such an answer
  begins with `_short`, which says how long the whole is, what is left out and
  which call gets the rest. The proxy of a spawned child says the same. What
  `carbon` reads for its own work, such as `materialize`, always comes whole.
- No agent is offered a tool that makes or ends tokens.
- Agents get tools of this program's own. `materialize` writes a read-only copy
  of a code tree, or of a lane up to a checkpoint, into the folder of `--folder`,
  and `discard` deletes such a copy. `patch` changes code on a lane, `land` lands a lane if it still is what
  was tested, `publish` pushes the trees of a cut that the agent names, each with
  its remote, and `watch` waits until a run has ended (with `--runs <tool>`).
- `watch` also ends, without an error, as soon as a notice waits for the agent.
  It answers the run as it last saw it and the notice. Each of its looks counts
  as a call of the agent's, and a server may refuse calls while a notice is not
  acknowledged. After the acknowledgement the agent can watch again.
- A server may give a notice to every caller in place of a result until the caller
  closes it. These tools then answer that notice whole and not as an error, and
  say which call it stands for and what was done before it. A `watch` under way
  ends with it and the run as it last saw it. The program never closes the notice
  and never sends the call again: both are the agent's.
- A `watch` ends with the session it began in, and stops when the harness gives
  its call up. An agent has three at once at most.
- These tools touch no file outside that folder. A link that leads out of a copy
  is not written, and a copy you made yourself is never discarded. `patch` takes
  new files from the folder, but none of a copy.
- A copy notes the agent that made it and the program it was made through. When
  a hook reports that a helper has finished, the helper's copies are deleted; one
  that goes on afterwards is told so once. When a hook reports that the harness's
  run has ended, all copies made through the program are deleted.
- When only the program ends, as when the harness starts it anew, its copies stay
  for ten minutes. An agent of the same run that makes a call through the next
  program in that time keeps its copies. An agent of another run never gets them.
  The rest is deleted by any program that runs on the folder then or starts on it
  later, and `carbon mcp clear-copies` does the same by hand. After a crash the ten
  minutes begin when another program, or that command, first finds it. The copies
  of a program that still runs stay, and so does a copy that notes no owner.
- Give each computer a folder for copies of its own. On a shared or network
  folder, a program may not see that one on another computer still runs, and then
  deletes its copies.
- Clearing the chat, as with `/clear`, deletes no copies. Those of helpers from
  before it may stay until ten minutes after the program ends.
- The harness asks you before a call lands code, reviews, approves, cuts,
  renders, pushes, publishes a site, or starts or resumes a pipeline. A call that
  would land code without a lane is refused. `--ask false` switches both off.
- Nobody is asked before an agent writes a page. In a public workspace, anyone
  can read it at once.

With `--harness codex` the program serves Codex instead of Claude Code:

- Codex starts one program for all its agents only when that speaks MCP
  `2026-07-28`. This program does, beside the older revisions.
- The hook names the call, and the agent is the thread Codex itself puts on the
  hook's message. What the message or the agent says about it is not read. Codex
  does not say a helper's type, so `--helper-types` has no effect.
- A plugin of Codex cannot ask you for a profile. The main agent works under the
  one `carbon` uses, and helpers under the one that `CARBON_HELPERS` names in the
  environment. Without it they work under the main agent's.
- Codex cuts the middle out of a long answer without telling the program. So the
  answer of the tool of `--first` comes in parts of at most 35,000 bytes, one
  call each. In the middle of each part stands a code. The next part is given
  for that code, and the agent's other calls are refused until every code came
  back. After a compaction it all begins again, with new codes.
- A code shows that the agent saw the middle of a part, not that it read every
  word. An agent that has one script print two parts together may lose text
  although it finds both codes. Each part asks it not to.
- Long answers of other tools are passed on as they are. Codex marks where it
  cuts them.
- Whether you are asked before a call lands code is up to your Codex settings.
  `--ask` there only refuses a call that would land code without a lane.

With `--harness grok` it serves Grok:

- Grok says nothing about the agent with a call, but it tells its hooks. So the
  hook is `carbon mcp caller`. Before each call it leaves a ticket in the folder
  of `--tickets` and puts the ticket's name into the call. The program takes both
  away again. A ticket holds once, for one agent, one tool and one input.
- A call without a good ticket is refused, and so is one of more than 128 KiB:
  Grok shows a hook only a part of it.
- The folder is open to your user only. A ticket holds no token, and of the
  call's input only a digest.
- **An agent with a shell, or one that may write files anywhere, can forge a
  ticket and so act under another agent's name.** Agents are told apart, not
  walled off from each other.
- The answer of the tool of `--first` comes in parts, as for Codex, but of at
  most 19,000 bytes.
- Tools are listed as `lanes_get`, not `lanes.get`: Grok leaves out a name with a
  dot.
- Whether you are asked before a call lands code is up to your Grok settings.

The plugin in `repos/carbon-plugin` brings the hooks and starts the program, in
Claude Code, in Codex and in Grok. These names are for people to type:

| Where | What you type |
| --- | --- |
| In a shell, once | `carbon auth login`, then `carbon -w <workspace> config profiles create <name> --grant <grant> --activate` |
| In a shell, to see whether agents can be served | `carbon mcp proxy --agents --check`, with `--main <name>` for a profile that is not the one in use |
| In Claude Code, once | `/plugin marketplace add 100monkeys-ai/carbon-plugin`, then `/plugin install carbon@100monkeys-ai` |
| In Claude Code, to name other profiles | `/plugin configure carbon@100monkeys-ai`, then `/reload-plugins` |
| In a shell, once, for Codex | `codex plugin marketplace add 100monkeys-ai/carbon-plugin`, then `codex plugin add carbon@100monkeys-ai` |
| In a shell, once, for Grok | `grok plugin install 100monkeys-ai/carbon-plugin#grok --trust` |

The other options above are the plugin's to give, and the names of the tools are
the agents' to use.

`--reach` narrows the child to a workspace, and optionally to one tree path and
one lane in it (`<uuid>:<tree_path>:<lane>`). `--tools`, `--role-cap viewer`
and `--lifetime` narrow it further. A child never holds `tokens.spawn`,
`tokens.exchange` or `tokens.mint_execution`. A spawn past the grant's cap is
refused before anything runs, naming the cap and the live children.

A child spawned this way is **not isolated**. It runs as you, where your other
credentials can be read, and the broker's socket is guarded only by your own
file permissions, so its narrowing is not a security boundary. `carbon spawn`
needs a Unix socket: Linux or macOS.

### What each command needs

A credential reaches a tool only when the workspace role and the token's tool
preset both allow it. The Carbon MCP API names the role each tool needs
(specification chapter 8.2); the presets are Carbon Forge's.

| Commands | Tools | Role | Smallest preset |
| --- | --- | --- | --- |
| `tree get`, `tree grep`, `materialize`, `blob get`, `lane list`, `lane get`, `lane diff`, `lane conflicts`, `lane review`, `cut list`, `cut notes`, `archive verify`, `archive deploy-status` | the reads | viewer | `scm_reader` |
| `lane approve`, `cut approve` | `lanes.approve`, `snapshots.approve` | viewer | `scm_agent` or `scm_release` |
| `lane create`, `patch`, `lane abandon`, `clearance request` | lane and tree writes | editor | `scm_agent` |
| `lane land` | `lanes.land` | editor | `scm_agent` or `scm_release` |
| `cut`, `cut prepare`, `archive render` | `snapshots.cut`, `snapshots.prepare`, `archives.render` | editor | `scm_agent` or `scm_release` |
| `release show`, `release list` | `releases.get`, `releases.list` | viewer | `scm_reader` |
| `release prepare` | `releases.prepare` | editor | `scm_agent` or `scm_release` |
| `release make`, `release abandon` | `releases.make`, `releases.abandon` | editor | `scm_release` |
| `release fix` | `releases.get`, `trees.apply_patch` | editor | `scm_agent` |
| `archive push`, `archive publish` | `archives.push` | admin | `scm_release` |
| `api catalog`, `api diff` | `tools/list` with every SCM tool | any | `full` (no SCM preset holds them all) |

So an agent that writes lanes signs in with the editor role and `scm_agent`,
and a separate `release` profile with the admin role and `scm_release` cuts
and pushes. A command whose tool the credential is not offered fails before
it calls it, naming the tool; `carbon tools` lists what the credential is
offered.

### Tokens

Tokens still work, and CI should use them: a browser sign-in is for people.

```sh
carbon auth login --with-token   # paste an API token; input is hidden; checked against the server
```

With stdin not a terminal, `carbon auth login` reads a token from stdin, so
scripts keep working. A token is never accepted as a command-line argument,
never printed, and never written to the config file (ADR-0002 D4); a
profile keeps it in the OS keychain, or in the file store when it asks for one
(below). `carbon` uses, in order:

1. `--token-stdin`: the first line of stdin (`printf '%s\n' "$TOKEN" | carbon --token-stdin ...`);
2. `CARBON_TOKEN`;
3. the profile's token store: the sign-in, or a token stored by `auth login --with-token`.

In CI use `CARBON_TOKEN` with narrowly scoped tokens: a read-only token for
`materialize`, a lane-scoped token for writes.

On Carbon Forge every instance's host serves the same MCP server, so any
token works at the default `https://carbonforge.dev/api/mcp` as well as at
`<instance>.carbonforge.dev`. What a credential reaches is its own scope, not
the host you call: an instance-scoped token reaches its instance, an apex
token every instance you belong to. On the consent page of a browser sign-in,
choose the reach the same way: tick **Apex** to reach every instance you
belong to, or leave it off to bind the sign-in to the instance whose host you
signed in at. Pass `--instance` (or `CARBON_INSTANCE`) to resolve a workspace
slug within an instance.

A call that names a workspace the credential does not reach is refused with
"You are not a member of that workspace.", the same words whether you are no
member of it or the token's reach leaves it out. `carbon` adds a hint: this
token's permissions don't reach that workspace. The token decides, so the
fix is on the token: in Carbon Forge, under Settings, API tokens, widen its
reach (its instances and workspaces, or **Apex** for every instance you
belong to), or use a credential that already reaches the workspace.
`carbon auth status --check` shows how you are signed in.

To give the credential to another program, for example a build script that reads
the record, run it under `carbon exec`. The child gets the chosen profile's
`CARBON_TOKEN` (with a sign-in, a fresh access token, good for an hour),
`CARBON_SERVER`, `CARBON_PROFILE`, `CARBON_WORKSPACE` and `CARBON_INSTANCE`, and
carbon prints none of them:

```sh
carbon exec -- npm run sync-spec
```

Set
`CARBON_KEYRING=off` where no keychain exists. `--debug` prints every request
and response with `Authorization` redacted.

Each call to the OS keychain may take 10 seconds (`CARBON_KEYCHAIN_TIMEOUT`
sets another bound, 1 to 600). A keychain that is locked, or whose service is
not answering, waits on an unlock prompt that on a machine with no desktop
session no one can see; carbon then stops with exit 1 and says so. Unlock it
(on Linux, `gnome-keyring-daemon --replace --unlock` reads the keyring
password on stdin), or pass the token in `CARBON_TOKEN` or with
`--token-stdin` and set `CARBON_KEYRING=off`. A keychain that stalls never
turns into the file store by itself: the error names the setting that does.

### Rate limits

Carbon Forge limits the calls each token makes. A call over the limit is
answered HTTP 429 before it reaches any tool, with how long to wait; carbon
says so on stderr (`carbon: the server is rate limiting this token (HTTP 429);
trying again in 1 s`), waits that long, doubling on each retry up to 30
seconds, and sends it again: a read, or a write that carries an
`idempotency_key`, whose repeat answers the first call's result. A write
without a key is not sent again; carbon stops at once and says so. It waits at most 60 seconds in all for one
command (`CARBON_RATE_LIMIT_WAIT` sets another bound; `0` never waits), then
stops with exit 1 and says it gave up. Agents that share one profile share its
token's limit unless each acts in its own session (`--session`, above), whose
limit is its own.

A server opens the sessions of one seat one after another. When many agents
start at once on one seat, it refuses a call whose turn did not come in time,
and has opened nothing for it. carbon then says so on stderr (`carbon: the seat
is busy opening other sessions; trying again in 1 s`), waits as long as the
server asks, and sends the call again. It does so for at most 60 seconds, the
server's own time included, and `CARBON_RATE_LIMIT_WAIT` sets this bound too.
After that it stops with the server's sentence. A command that still has a good
token for its session goes on with that one and does not wait.

### A write with no answer

When the connection drops, or a proxy answers in the server's place (HTTP
500 to 599), nothing says whether a write was done. carbon does not send it
again. It stops with exit 1, says that the server may have done it, and names
the call that shows it, such as `carbon call cuts.list` after a cut. A write
that carried an `idempotency_key` can be sent again with the same key: if the
first call was done, the server answers that call's result and writes nothing.
A script that repeats commands should look first in the same way. A harness
behind `carbon mcp proxy` is told the same, as the error of its call.

### Kept sessions

A token's first call opens an MCP session and asks the server for its tools.
carbon keeps both, so each later call of that token is one request. They are in
`<cache dir>/carbon/sessions` (`CARBON_CACHE_DIR` names another), readable by
you only, and hold no token.

- **One token, one session.** A session is found only by the token, profile,
  `--session`, server and carbon version that opened it. A server refuses it to
  any other token.
- **A session the server ended** is opened again, and the call it refused is
  sent once more; the server refused it before running it.
- **The tool list** is asked for again when the server says that a tool's
  schema changed, when it refuses a call's arguments, when the kept list lacks
  the tool or argument a command needs, and after 15 minutes. `carbon tools`
  and `carbon auth status --check` always ask.

Deleting the directory costs only the requests it saves.

### The file store

On a machine with no desktop session, a keyring daemon that restarts comes
back locked, and every `carbon` call waits on it until a person unlocks it.
The file store keeps tokens where nothing locks them. A profile uses it with
`token_store = "file"` in the config (`carbon config set token_store file`, or
`--token-store file` when `config profiles create` makes it; a grant-backed
profile is made with its via profile's setting),
and every profile does while `CARBON_KEYRING=file` is set.

```sh
carbon --profile worker-5 auth migrate --to file   # moves what the keychain holds
carbon --profile worker-5 auth status              # token store: files in ..., encrypted with systemd-creds
```

Each credential is one file in `$XDG_STATE_HOME/carbon/tokens/` on Linux
(`~/.local/state/carbon/tokens/` when it is unset; the platform's state or
local data directory elsewhere; `CARBON_TOKEN_DIR` names another), named by a
digest of the server and profile, so a listing shows neither. The directory is
mode 0700 and each file 0600, written whole to a temporary file and renamed
into place. Where `systemd-creds` can encrypt (the host key, or the TPM when
the machine has one), each file is encrypted with it; otherwise the file is
plaintext, and `carbon auth status` says which. `CARBON_SYSTEMD_CREDS` names
another program, or `off` for plaintext files.

`carbon auth migrate --to file` moves the profile's sign-in, and the token it
holds under a seat grant, from the OS keychain to the file store, and sets
its `token_store`; `--to keychain` moves them back. Each credential is
written, read back and compared by fingerprint (the first 16 hex digits of
its SHA-256) before it leaves the old store, and only the fingerprints are
printed. The keychain must answer for the move: unlock it first. When it
cannot be read, nothing is moved and the error names the way without it:
`carbon config set token_store file`, after which a grant-backed profile takes
a new token at its next call and any other signs in again.

What it protects against: other users of the machine, and anything that
reads the files without running as you. What it does not: a plaintext store
is readable by every program running as you, as an unlocked keychain is, and
an encrypted one by every program that can run `systemd-creds decrypt` as
you. Keep a file store on machines whose user runs only what you trust, and
prefer short-lived, narrowly scoped tokens there.

## Configure

```sh
carbon config set workspace 9cdb44d4-8f08-4972-9482-2f1b895ee432
carbon config set server https://carbon.example.com/api/mcp   # any other conforming server
carbon config set server acme.carbonforge.dev                 # a bare host means https://<host>/api/mcp
carbon config show
```

The config file (`<user config dir>/carbon/config.toml`, or `CARBON_CONFIG`)
holds the profiles. `config set` and `config unset` change the chosen profile's
`server`, `workspace` or `instance`. The top-level keys are the profile
`default`, any other is a `[profiles.<name>]` table, and `active` names the
active profile:

```toml
active = "agent-a"
workspace = "9cdb44d4-8f08-4972-9482-2f1b895ee432"   # the default profile

[profiles.agent-a]
server = "https://acme.carbonforge.dev/api/mcp"
workspace = "c8b0fadf-176c-418a-a8a4-a148dcf9fd1d"
```

A file holding a `token` key anywhere, a `[profiles.default]` table, or an
`active` that names no profile is refused.

**The workspace is explicit on every call** (ADR-0002 D3): `--workspace`, then
`CARBON_WORKSPACE`, then the config default. `carbon` passes `workspace` on
every tool call and never calls `me.set_current_workspace`, whose pointer
every session on a token shares. With no workspace, a command is refused before
any request is sent.

| Flag | Environment | Meaning |
| --- | --- | --- |
| `--server <url\|host>` | `CARBON_SERVER` | MCP endpoint; a bare host means `https://<host>/api/mcp`; default `https://carbonforge.dev/api/mcp` |
| `-w, --workspace <uuid\|slug>` | `CARBON_WORKSPACE` | the workspace every call acts in |
| `--instance <slug\|uuid>` | `CARBON_INSTANCE` | instance to resolve a workspace slug in (apex tokens) |
| `-t, --tree <path\|uuid>` | `CARBON_TREE` | the code tree for tree, materialize, patch and archive commands |
| `--profile <name>` | `CARBON_PROFILE` | the profile (see [Profiles](#profiles)) |
| `--grounding-code <code>` | | the code the server answered with its grounding, where it asks for one on each call; give it on every command, for `carbon` does not keep it |
| `--token-stdin` | `CARBON_TOKEN` | the token (see above) |
| `--json` | | JSON output, for every command |
| `--debug` | | print requests and responses to stderr, credentials redacted |
| `--ignore-version` | | proceed against another major Carbon MCP API version |
