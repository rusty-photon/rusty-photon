# `rusty-photon-atomic-file` Crate Design

How rusty-photon writes a file whole: a FITS frame, a sidecar, a config, a
state record, a certificate, a private key. Every such write in the
workspace goes through this crate, so the steps that make it survive a
crash, a power cut, a reader holding the file and a scanner walking the
directory live in one place.

This is a workspace library, not a service. It depends on `tempfile` alone,
so a consumer (rp-fits, the config crate, every service that keeps state)
inherits no serialiser, runtime or config machinery to get it.

## Scope

- Replace a file with a body, or create it (`write`, `AtomicWrite::write`),
  or with what a streaming writer produces (`AtomicWrite::write_with`).
- Create a file only if none is there, never touching one that is
  (`AtomicWrite::write_if_absent`).
- Choose the mode a written file gets: private, readable or restricted.
- Choose whether the write is synced: durable, or unsynced for a cache.
- The pieces the writes are built from, public for anything unusual:
  `StagedFile`, `persist_replacing` and `sync_directory`, which makes a
  caller's own renames and removals in a directory survive a power cut
  (`rp`'s move of a target's frames).

Out of scope: appending to a file (a spool's append, a log), writes that
must change several files together, and reading.

## A write, step by step

1. **Stage beside the destination.** The parent directory is created if it
   is missing (a bare file name stages in the current directory; a path
   with no parent, such as `/`, is `InvalidInput`). The body is written to
   a `StagedFile` there, so the rename stays on one file system, where it
   is atomic.
2. **Keep the replaced file's owner and mode** (Unix), per the mode below.
3. **Sync the staged file** (a synced write).
4. **Rename it over the destination** with `persist_replacing`.
5. **Sync the directory** (a synced write, Unix), so the rename itself
   survives a crash.

A reader sees the old file or the new one, never a partial one. A write
that fails before the rename leaves the old file as it was and removes the
staged file.

## Modes

The mode bits apply on Unix; Windows has none to set, and there every mode
writes the same way.

| Mode | A new file | A replaced file | For |
|------|-----------|-----------------|-----|
| private (default) | `0o600` before the umask | keeps its mode | configs (which can hold credentials), FITS frames, sidecars, state |
| `readable()` | `0o666` less the umask, as `std::fs::File::create` gives | keeps its mode | files other users read: doctor's certificates |
| `restricted()` | exactly `0o600` | exactly `0o600` | secrets: private keys, the ACME account and config, the observatory credential |

Every mode keeps a replaced file's **owner**. A privileged caller — doctor
under `sudo` against a packaged install — then never leaves a file the
owning service can no longer read. A write that cannot keep the owner (an
unprivileged caller replacing a file another user owns) fails with
`PermissionDenied` rather than changing who owns the file. The owner is
applied before the mode, because `chown` clears setuid.

A restricted write's staged file is created `0o600`, so a secret's bytes
never exist under a looser mode, and it is set to exactly `0o600` after,
whatever the umask made of it.

## Synced or unsynced

A write is synced unless `unsynced()` says otherwise: the staged file is
synced before the rename and the directory after it. An unsynced write
skips both. The rename is still atomic, so a reader never sees a partial
file, but a power cut can lose the write. It is for data that can be
rebuilt: `sky-survey-camera`'s cache of downloaded survey images.

## The staged file on Windows

A `StagedFile` on Windows shares delete access only, so no other process
can open it to read or write while it is staged. A process that walks the
directory on its own schedule — a sync client such as Syncthing, an
indexer — and comes across the file mid-write is refused, and finds it
again under its final name. Had it held the file open without delete
sharing, the rename would be refused with a sharing violation until it let
go. The rename itself opens the file for delete, which that sharing admits.

## The rename

`persist_replacing` renames with `std::fs::rename`, not `tempfile`'s
`persist`, and `clippy.toml` disallows `persist` workspace-wide. On Windows
`persist` is a bare `MoveFileExW`, refused with `ERROR_ACCESS_DENIED` while
any other handle holds the destination open (a reader of the file, a test
polling it, an indexer). `std::fs::rename` retries that refusal with a
POSIX-semantics rename, which replaces the file the way `rename(2)` does:
the reader keeps the contents it opened. A reader that opened the
destination without delete sharing still refuses the replace.

A failed rename removes the staged file. When that removal fails too, the
error says so and names the staged file left behind, so an orphan beside
the destination is never silent.

## Symlinks

Nothing is ever written through a symlink:

- The staged file is created exclusively under a random name, so a file or
  symlink already at that name fails the create.
- The rename replaces a symlink at the destination with the new file; the
  link's target is never opened for writing.

What a symlink at the destination lends the new file depends on the mode.
A private or readable write takes the owner and mode of the link's
**target**: those are what a reader of the path effectively saw, while the
link's own are a fixed `0o777` and its creator's uid. A restricted write
takes nothing from a symlink — following one would let a planted link hand
a secret to its target's owner — and the file that replaces the link
belongs to the writer.

## The no-clobber write

`write_if_absent` stages and syncs the body like any write, then links it
into place only if no file is there. It returns whether it wrote. An
existing file is never touched, even one created between the check and the
link. The config crate's first start writes a service's default config
this way.

## Consumers

| Consumer | Write |
|----------|-------|
| `rp-fits` | FITS frames (`write_with`, streaming) |
| `rp` | exposure sidecars |
| `rusty-photon-config` | `save` (configs, setup-page saves, ap-mount's state record, pa-falcon-rotator's sync record) and the first start's default (`write_if_absent`) |
| `session-runner` | the blackboard, the run manifest, the night's state |
| `star-adventurer-gti` | the park pose and the mount-state record; its startup probe stages a `StagedFile` to test the directory |
| `guider` | the calibration store and the master darks |
| `planetarium-bridge` | the spool's rewrite |
| `sky-survey-camera` | the survey cache (unsynced) |
| `doctor` | certificates (readable); private keys, the ACME account, `acme.json` and the observatory credential (restricted) |
