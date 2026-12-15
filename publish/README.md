# `senko-publish` command contract (v1)

The native command the agent runs to put an app it built on the web. Platforms: iOS, Android.
Both must behave exactly as described here; `fixtures/` is run by both test suites.

```
senko-publish deploy <folder> [--name NAME] [--app ID] [--delete-class NAME]...
senko-publish list
senko-publish status <app>
senko-publish errors <app>
senko-publish pause <app>
senko-publish resume <app>
senko-publish delete <app>
```

`<app>` given as a URL is matched by its host name alone, whatever path or query follows; given
as an id it is matched exactly.

`<folder>` is a guest path strictly below `/var/senko/workspace`, `/var/senko/attachments` or
`/var/senko/shared`, or strictly below one mount (`/var/senko/mounts/<name>/<folder>`). The roots
themselves and a whole mount are refused with `usage`: they are too wide to publish as one app.
The path is taken as written after removing `.` segments and repeated or trailing slashes; a
path with a `..` segment is refused. No component of it, as it exists on disk, may be a symbolic
link: a link would let the sheet name one folder while another is packed. `<app>` is an app id or its URL. `--help`,
`--compact` and `-q` work as in the other native tools, and output uses their envelope.

The install's access token never enters the sandbox: the host makes every backend call.

## Consent

Nothing reaches the web without the person tapping a button in a native sheet. The agent cannot
answer it.

| When | Sheet |
|---|---|
| `deploy` of a folder this device has no app for | **publish**: name, folder, file count, size, "Anyone with the link can open it." |
| `deploy --app ID` | **replace**: the same, plus the URL whose contents will be replaced |
| `deploy` of a folder already linked to an app | none |
| `delete` | **delete**: name and URL, "The app and everything it stored will be deleted." |

The publish and replace sheets also show the publishing terms when the account has not accepted
the current version; tapping Publish accepts them (`POST /v1/apps/terms`) before the deploy.

Before asking, the command calls `GET /v1/apps`. That tells it whether the terms are accepted,
whether the account can publish (`subscription_required` otherwise, without asking), and, for
`--app` and `delete`, the app's name and URL (`not_found` when the id is not the owner's).

When nobody can answer (the app is not in the foreground, it is locked, or the run came from an
automation, a suggestion, Siri or the Watch) `deploy`, `delete`, `pause` and `resume` fail at
once with `needs_user`, before any backend call: each of them changes what the public sees.
`pause` and `resume` show no sheet, but still need someone there. `list`, `status` and `errors`
only read and always work. A platform may be stricter about what counts as someone
being there (Android also requires the command's chat to be the one on screen).
Dismissing the sheet in any way is Cancel. A sheet nobody answers for five minutes is
`needs_user`.

**An update still needs someone there.** A `deploy` of an already linked folder shows no sheet,
but it is refused with `needs_user`, before any backend call, under the same conditions: an
agent running unattended must not be able to change what a public address serves.

While a sheet is showing, nothing the agent can run may press its buttons. A tool that can send
taps or key events to the screen refuses to while a sheet is pending. The sheet's buttons do not
respond for the first 0.7 seconds after it appears, and a second sheet is shown only after the
first has fully gone, so a tap meant for one cannot land on the next.

A second `deploy` of a chat and folder while one is still running fails at once with
`deploy_in_progress` (exit 8).

## Which app a folder is

Each device keeps a record of chat id + folder path → app id. Nothing is written into the folder.
A successful deploy saves the record; a successful `delete` removes every record for that app.

If a deploy of a linked folder answers `404 not_found`, the app may have been deleted elsewhere,
or publishing may be switched off (which answers 404 on every route). The command calls
`GET /v1/apps`: only when that succeeds and the app is not in it is the record dropped, and the
deploy then starts again as a first deploy, with the sheet. Otherwise the record stays.

When an app is confirmed gone, every record for it is dropped, in every folder and chat.

**A first deploy that nobody heard back from.** Before a deploy that would create an app is
sent, the device notes chat + folder → the app's name as *pending*, together with the ids of
every app the owner already had (from the list it fetched before asking). Success clears the note. So
does a `4xx` reply to a deploy that was creating a new app: the backend keeps nothing then. The
note stays when there was no reply, when the reply was `5xx` (the backend keeps the app's row
and may have published it), and when the deploy was catching up with a pending app and was
refused for any reason. While the note stays the app may exist. On the next deploy of that
folder the command looks, in the list it fetches before asking, for an app with that name that
no folder on this device is linked to and that was **not** among the ids noted before the
attempt, the most recently updated first. A name alone proves nothing: an app that already
existed is never taken for the one the lost attempt made. If one is found the deploy goes to it
instead of creating a second app, and because it replaces what that address serves, the sheet is
the **replace** sheet naming its URL (the publish sheet when it has no URL yet).

## Packing a folder

- Regular files only, by path relative to the folder, `/`-separated, sorted by path. Anything else
  (a pipe, a socket, a device) is skipped without being opened.
- After the last file is read the folder is listed again; a file added, removed, or changed in
  size or modification time since the first listing is `folder_changed`.
- Skipped, and listed under `skipped`: symbolic links (never followed), and any entry with a path
  segment starting with `.`. At most the first 100 skipped paths are listed, so a `.git` folder
  does not flood the output.
- `missing_index` when there is no top-level `index.html`. This is checked first.
- Then `too_many_files` over 1,000 files, then `too_large` when they total more than 20,000,000
  bytes.
- The folder and everything under it is reached through one opened directory, never by walking
  its path again: a folder swapped for a link while it is being read is not followed. A file is
  opened without blocking and checked to be a regular file after it is open.
- `folder_changed` when a file's size or modification time differs between listing and reading.
- The app's name: `--name`, else `name` in a top-level `senko.app.json` that parses as an object,
  else the folder's last path segment. Control and invisible formatting characters (Unicode
  categories Cc and Cf) are removed, each run of white space becomes one space, the ends are
  trimmed, it is cut to 80 Unicode scalars, and trimmed again. White space is Unicode
  `White_Space`. An empty result falls through to the next source, and finally to `App`; an
  explicitly empty `--name ""` is a `usage` error. The sheet shows this cleaned name, and shows
  the folder path with control and formatting characters removed.
- `senko.app.json` is read as strict JSON (no comments, no single quotes).

The device does not check `worker.js` or plan limits. The backend and the publisher do, and
their error codes and messages are passed to the agent unchanged.

## Output

Success `data`:

| Subcommand | `data` |
|---|---|
| `deploy` | `{"id","url","status","files","bytes","skipped":[paths],"created":bool}` |
| `list` | `{"apps":[app…],"limit","can_publish"}` |
| `status` | one app |
| `errors` | `{"errors":[{"t","path","message"}]}` |
| `pause`, `resume` | the app |
| `delete` | `{"deleted":true}` |

An app is `{"id","name","url","status","paused_reason","updated_at","folder"}`; `folder` is the
guest path this device and chat published it from, or `null`.

## Exit status and error codes

| Exit | Meaning | `error.code` |
|---|---|---|
| 0 | Done | |
| 2 | Wrong usage, or the folder does not exist or is outside the chat's files | `usage` |
| 3 | Nobody can answer the sheet | `needs_user` |
| 4 | The person chose Cancel | `cancelled` |
| 5 | Publishing is off, there is no Senko account, or the backend cannot be reached | `unavailable` |
| 6 | Not allowed | `subscription_required`, `terms_required`, `blocked`, `app_limit`, `not_found` |
| 7 | The app was refused | the code given: `missing_index`, `too_large`, `too_many_files`, `folder_changed`, `bad_path`, `bad_import`, `missing_class`, `class_removed`, `bad_manifest`, `bad_file`, `worker_too_large`, `republish_required`, … |
| 8 | The app is busy | `deploy_in_progress` |
| 9 | Our failure | `publish_failed`, or the backend's code |

Mapping a backend reply: no reply → 5. `401` from any call → 5 (`unavailable`: this install has
no working Senko session). `404` from `GET /v1/apps` → 5 (`unavailable`). Otherwise
by `error.code`: the codes in row 6 → 6; `deploy_in_progress` → 8; any other `4xx` → 7; anything
else → 9. `error.message` is the backend's message.

## Fixtures

- `fixtures/pack/<name>/` are folders; `fixtures/pack/expected.json` gives each one's name, file
  list, byte total and skipped list, or its error code.
- `fixtures/cases.json`: `{"chat", "cases": [...]}`. Each case has `argv`; `folder` (the pack
  fixture standing at the folder path in `argv`, or null); `links` (folder path → app id, for
  this chat, before the run); `consent` (`accept`, `cancel`, `needs_user`, or `none` when the
  sheet must not be shown); `backend` (the calls expected, in order, each with `method`, `path`,
  an optional `body` subset, an optional `files` count for a deploy, and the reply's `status`
  and `json`; `status` 0 is "no reply"); `attended` (false when nobody is there; default true);
  `pending` (folder path → `{"name", "known": [ids]}` noted before the run; default none); and
  `expect`: `exit`, a `data` or `error` subset, `asked` (a subset of the sheet's request, or
  null), `links_after`, `pending_after` (folder path → name) and `pending_known_after` (folder
  path → ids). A key missing from `expect` is not checked.
