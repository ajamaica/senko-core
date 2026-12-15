# Editable presentation card

`slide-project` is a fenced JSON block returned by `senko-slides create` and
`senko-slides edit`. Both native chat renderers validate it and open the managed
presentation in Slides. It is a local project reference, never a filesystem or
web URL to execute.

```slide-project
{"path":"/var/senko/shared/Presentations/00000000-0000-0000-0000-000000000001.deckcraft","title":"Quarterly review","slides":8}
```

The UTF-8 body is at most 4 KiB. `path` must be exactly that directory prefix, a
UUID, and `.deckcraft`; the UUID is the managed library identity. `title` is
nonempty and at most 120 characters; `slides` is 0–2000. Invalid cards fall back
to the ordinary code block. Open verifies the project still exists. The CLI's
revision and SHA-256 content version stay outside the display card and must both
be checked for every assistant edit.
