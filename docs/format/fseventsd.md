# The event log in `.fseventsd`

macOS's fseventsd keeps a volume's file-system event log in `.fseventsd` at the volume's root. The directory is mode 0700 and holds:

- `fseventsd-uuid`, 36 bytes: the log's UUID.
- Log files named by a 16-digit hexadecimal event id, such as `00000000002eb776`. Each read-write session on macOS 27 and 26 left a pair with consecutive ids: a larger one (245 to 1,968 bytes in our fixtures and round trips) and one of 70 or 71 bytes.
- Optionally `no_log`, an empty file that keeps macOS from logging events on the volume (the census baseline uses it).

`enc-new` and `enc-new-100` are the only fixtures that have the directory. `enc-new-100` holds `00000000002eb776` (1,968 bytes), `00000000002eb777` (71 bytes) and `fseventsd-uuid`. A new volume that `hdiutil attach -nobrowse` mounted on macOS 27 had no `.fseventsd` 30 s later.

## A FIFO over the newest log hangs macOS's unmount

When the newest log's name holds a FIFO, macOS's own unmount does not return: `diskutil unmount` waits, and fseventsd sits in uninterruptible sleep (`ps` state `U`), presumably blocked opening the FIFO to append to its log. In the gate it waited for three hours, and we freed the VM by stopping it.

The step B gate (#74) met this on macOS 27.2.1 (26B131). One round's generated macOS operations renamed the fixture's FIFO `special/fifo` over `.fseventsd/00000000002f1968`, a 70-byte log that macOS had written in the round before. `harness/guest/fseventsd-fifo.sh` then showed the same with macOS alone, on a copy of the macOS-made `enc-new-100` with no russet commit, mounted read-write as the round trip mounts it:

| Renamed over `00000000002eb777` | `diskutil unmount` |
|---|---|
| an empty regular file | returned after 10 s |
| a FIFO made with `mkfifo` | still waiting after 180 s, fseventsd in state `U`, until the VM was stopped |

This is macOS's handling of its own directory, so the round trips no longer rename anything into `.fseventsd`, on either side. Through russet the state cannot arise in steps A and B: a rename over a name the session did not create is refused with `EPERM`, and macOS's logs are never the session's. From step D, which allows it, a rename of a FIFO over the newest log would leave a volume whose next macOS session hangs at unmount; the writer will need to refuse renames into `.fseventsd` there.
