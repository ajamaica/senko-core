# Language servers: licence record

Senko ships no language server and installs none.

- `servers.json` is Senko's own data (`LicenseRef-Proprietary`, like the engine). It names each
  server and the exact command that starts it.
- Every server in it runs on the person's own build machine. Senko looks for the command there
  (`command -v`) and starts it over SSH only when the person taps Start. Senko does not bundle,
  download or install any server, on the device or on the machine.
- So there are no rows below. A server whose code ships inside the app, or that Senko installs,
  would get a row here (name, version, licence read from the package's own metadata) before it
  ships. Only MIT, Apache-2.0 and the permissive licences that
  `src/shared/core/scripts/licenses.py` allows are acceptable.

| Package | Version | Licence | Where it comes from |
|---|---|---|---|
| (none) | | | |
