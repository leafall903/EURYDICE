# Repository branches

The default development branch is [Eurydice main](https://github.com/leafall903/Eurydice/tree/main). Fresh clones check out the native Rust server workspace, and new pull requests should target `main`.

| Ref | Purpose | Clone command or archive |
| --- | --- | --- |
| `main` | Native Rust server, Web 3D Scene Viewer, and Lua 5.4 Workshop/Mod workspace. Target for active development and pull requests. | `git clone --branch main https://github.com/leafall903/Eurydice.git` |
| ORPHEUS `archive/python` (tag) | Archived Python reference server with legacy launchers, extractors, and reference tests. | [Browse the original snapshot](https://github.com/leafall903/ORPHEUS/tree/cedec602c41ee14f158ea9fdd9f16d60e4f51f3d) |
| ORPHEUS `archive/*` (tags) | Historical feature and legacy branches. | [Original repository tags](https://github.com/leafall903/ORPHEUS/tags) |

To update an existing clone's remote default pointer after switching the GitHub default branch to `main`, run `git remote set-head origin -a`. This preserves the upstreams configured for existing local branches.

Run `git ls-remote --symref origin HEAD refs/heads/main` to verify the remote default branch. See [docs/STATE.md](STATE.md) for current gameplay and original-client evidence.
