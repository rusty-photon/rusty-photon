# `rusty-photon-shared-transport` Crate Design

One wire, many clients. The crate owns everything about a driver's link
to its device that is not the device's protocol: opening the conduit,
sharing it between the ASCOM devices and the poll task that talk over
it, putting one exchange on the wire at a time, keeping the device
stopped while no client is attached, and recovering a link that drops.
A driver supplies a codec, a way to open the conduit and five hooks,
and keeps its own cached state; the handshake and its identity check,
what the no-client state is, what a start does beyond it, the poll body
and the mapping of errors to ASCOM are the driver's.

This is a workspace library, not a service, and it knows nothing of
ASCOM. Every serial and UDP Alpaca driver in the workspace is built on
it ([Adopters](#adopters)), and `ap-mount`, a TCP and serial driver, is
designed onto it: the [reply shapes](#reply-shapes),
[silence and late replies](#silence-and-late-replies), the
[cold-start hook](#hooks) and the
[TCP opener](#opening-a-tcp-connection) are there for it.

```text
 ServerBuilder::build ─start()─► Arc<SharedTransport<C>>
                                   │ slot ─► cell ─► Arc<Connection<C>>
                                   │                   │ command lock
 ASCOM device ─acquire()─► Session<C> ──request()──────┤
 poll task ◄────────────── WhileOpen<C> ─request()─────┤
 supervisor ── on a wire failure: close, reopen,       ▼
               handshake, swap the cell's connection   FrameTransport
```

## Adopting the crate

### What a driver supplies

- **A `Codec`** ([Codec contract](#codec-contract)): typed `Command`
  and `Response`, an `Error`, `encode` and `decode` over whole frames,
  and the overrides its protocol needs, the
  [reply shape](#reply-shapes) of a command whose reply is not one
  frame among them.
- **A `TransportFactory`**, whose `open()` returns a fresh
  `Box<dyn FrameTransport>` on every open — a lazy first `acquire`, a
  cold `start` and every reconnect attempt. A serial factory calls
  [`open_serial_port`](#opening-a-serial-port) and wraps the stream in
  `SerialFrameTransport::new(stream, terminator, max_frame_size)` with
  its read and write timeouts. A TCP factory calls
  [`open_tcp_stream`](#opening-a-tcp-connection) and wraps the stream
  the same way, adding the reply filler its device sends. A UDP factory
  binds and `connect()`s a socket by its own rules (the GTi binds inside
  the mount's subnet) and wraps it in `UdpFrameTransport`.
- **`Hooks`** ([Hooks](#hooks)). `Hooks::noop()`, also the `Default`,
  does nothing, asserts trivially and has no cold-start hook.
- **A manager** wrapping `Arc<SharedTransport<C>>`
  (`SharedTransport::new(factory, codec, hooks)`) and the cache its
  hooks fill. `ServerBuilder::build()` starts the transport (`start()`,
  through the manager) before the HTTP listener binds, and
  calls `shutdown()` if anything after the start fails. A start that
  fails, for whatever reason (the port absent or held, a device that
  does not identify, a malformed answer or none), is logged at `warn!`
  naming the port and the cause, and the driver binds and serves its
  devices as not connected; nothing retries in the background, and a
  client's connect runs the start again through `start_at_connect()`
  ([The device side](#the-device-side)). A device that is off whenever
  its rig is idle would otherwise restart-loop its service all day.
  `BoundServer::start()` calls `shutdown()` once the HTTP server has
  stopped, on a shutdown and a reload alike, so the port and the
  supervisor are released before the service rebinds.

A request fails with `SessionError<E>`: `Transport` with a
`TransportError` (`Open`, `Io`, `Timeout` with the configured timeout,
`Eof` for a closed peer, `Framing`, or the retryable `Reconnecting`),
`Codec(E)`, or `SkipExhausted(n)` after `n` frames that did not match.
The lifecycle's own refusals are `Io` errors whose messages say what
happened. A silence that answers is not a failure: it reaches the codec
as a reply ([Silence and late replies](#silence-and-late-replies)), and
a line that will not settle after one is `Framing`, so the reply shapes
add no variant to either enum. The handshake returns the codec's error
type, so a codec's error carries transport failures too: a handshake
request that fails on the wire reaches the caller of `start()` or
`acquire()` as `SessionError::Codec`. A driver flattens both into its own error at the
manager's boundary, the `TransportError` arm being what
`rusty-photon-driver`'s `driver_error!` macro generates.

### The device side

One ASCOM device holds one `Session`, in a slot
`Arc<RwLock<Option<Session<C>>>>`. Two devices on one wire —
`ppba-driver`'s Switch and ObservingConditions — each hold their own,
and the last of them to release runs the last-disconnect hook.

`set_connected` holds the slot's write lock across the whole
check-and-modify: read the slot, `acquire()` or `close()`, store.
Without it, two concurrent `Connected = true` calls both see `None` and
both acquire; one session lands in the slot and the other is dropped,
released only by `Drop`'s detached fallback. The slot is the connected
state: `Connected` answers `slot.is_some() && is_available()`, and the
device keeps no flag beside it that could disagree.

A device's `Connected = true` calls `start_at_connect()` through its
manager before it takes the slot lock. Under `acquire_lock`, the lock
every start takes, it cold-starts a transport no start has published
(`is_service_lifetime()` false), so a device absent at boot is opened by
the first connect that finds it present, and the transport then serves
as though the boot start had succeeded, supervisor included. A start
that fails returns its own error and leaves the transport unstarted for
the next connect; the manager wraps it in an error naming the port,
which the device answers as `NOT_CONNECTED`. Two connects that race
start the transport once: the second waits on the lock and reads the
mode the first left. A transport that has started is never started
again here: its supervisor owns the recovery of a lost link, and a
fresh start would take the supervisor away and, failing, leave nothing
to retry. So while the supervisor reconnects, `start_at_connect()`
answers `TransportError::Reconnecting`: an `acquire()` during a
reconnect hands out a session, and a `Connected = true` that stored it
would succeed while `Connected` read `false` until the link recovered.
Refused, a connect that succeeds reads back as connected. A device that
already holds a session keeps it; the session follows the recovered
link, and the device reads connected again with no second connect.
`ap-mount`'s start at a connect runs its cold-start hook too: the start
a connect runs is the start, its own work included
([Hooks](#hooks)).

Work that must not reach the device until the transport serves asks the
transport, not its two flags. `is_serving()` is `true` while a session's
request goes on the wire: available, not reconnecting, and no
[safety debt](#the-safety-debt) outstanding, which is what
[the request gate](#the-request-gate) checks. Reading the flags alone
misses a debt that a publish has not yet seen. `wait_until_serving()`
resolves once `is_serving()` holds: at once on a serving transport, and
otherwise at the publication that makes it serve, which is a cold start,
a lazy 0→1 or a recovery the [publish gate](#the-publish-gate) lets
through. A withheld recovery wakes nobody. Each of those publications
wakes every waiter through a `Notify`, and the waiter registers before it
reads the state, so a publication between the read and the wait still
ends it. A transport that never serves again never ends the wait, so a
caller selects it against whatever else ends its own. Neither promises
the moment after: the transport can be out of service again by the time
a request goes out. The GTi's power watch waits this way for the power-up
check a reconnect's handshake left owed, because that handshake runs
before the transport serves again. `ap-mount` refuses its own page
commands and its initialization while `is_serving()` is false. Its
safety-work stall still reads the two flags, because the poll it measures
goes past the request gate and runs whenever the conduit is up.

A disconnect closes the session with `close().await` rather than
dropping it, so the last-disconnect hook has run before the ASCOM call
returns, and fallible work after `acquire()` closes the session the
same way before it returns its error, as the GTi's mount does. A task
that must outlive its device's connection holds a session of its own —
the GTi's slew, park and pulse-guide watchers do — and the
last-disconnect hook waits for the last of them.

### Adopters

`dsd-fp2`, `gemini-powerbox-adv3-driver`, `pa-falcon-rotator`,
`pa-scops-oag`, `ppba-driver`, `qhy-focuser`, `star-adventurer-gti`
and `upbv2-driver`. All eight call `start()` from
`ServerBuilder::build()`, serve on when it fails, and run
`start_at_connect()` at every client's connect, so every production
transport that has opened runs in `ServiceLifetime`. `star-adventurer-gti` is the one with a UDP
transport, and the one whose last-disconnect hook puts anything on the
wire. None of the eight declares a reply other than one frame, sets a
reply filler or a cold-start hook, or sends anything from its poll but
inquiries, so nothing the crate holds for `ap-mount` changes what any
of them does. Every one keeps the [default](#codec-contract) input
discard before each command, which on the GTi's UDP link is a no-op
([Silence and late replies](#silence-and-late-replies)).
`rusty-photon-driver` depends on the crate
for `TransportError`, and `transport-doubles` for its test doubles
([Testing](#testing)).

## Lifecycles

`SharedTransport` holds the refcount of live sessions, the slot with
the current connection cell, the poll task, the supervisor and the
mode, under two lifecycles.

**`LazyAcquire`** is what a transport gets when nothing calls `start`,
as in a driver's unit tests. The conduit follows the clients.

- The 0→1 `acquire` releases what a previous lifecycle left behind
  ([Giving the port back](#giving-the-port-back)), opens the conduit,
  runs the handshake, pays any [safety debt](#the-safety-debt), builds
  the poll future and publishes the slot. A failure or panic before the
  publish rolls the refcount back, so the next `acquire` opens again.
- A later `acquire` bumps the refcount and clones the slot's cell.
- The last release marks the transport unavailable, cancels the poll
  task, runs `on_last_disconnect`, closes the conduit and empties the
  slot.
- `shutdown()` closes nothing and `Hooks::shutdown` never runs; it
  only retires the transport, as it does in either mode, so a later
  `start_at_connect()` opens nothing. There is no supervisor: a conduit
  that fails stays in the slot, its requests failing, until every
  session is released and the next 0→1 opens a fresh one.

**`ServiceLifetime`** is what `start()` opts into: the conduit opens at
`start()` and closes at `shutdown()`, whatever the clients do. The
device is validated at boot, the port lives as long as the driver, the
handshake is paid once, the poll runs whether or not a client asks, and
a lost link is the supervisor's to recover, not the next client's.

- A cold `start()` releases what was left behind, the supervisor
  included, opens the conduit, runs the handshake,
  [asserts the no-client state](#the-startup-gate), runs the cold-start
  hook if the driver has one, builds the poll future, publishes the
  slot with the refcount at zero, and spawns the poll task and then the
  supervisor. An error returns with nothing
  published, and a guard clears the flags so a failed start never reads
  as serving or as being retried. The guard logs at `debug!`: the error
  is the caller's to report.
- `start_at_connect()` runs that cold start under the same lock when
  no start has published, does nothing on a transport that has started,
  and answers `TransportError::Reconnecting` while the supervisor
  recovers it ([The device side](#the-device-side)). After a
  `shutdown()` it opens nothing and answers "transport has been shut
  down", whether or not a start had published. `ap-mount` runs it in a
  task of its own, so a client that hangs up does not drop the start,
  and that task can take the lock after the service's shutdown has
  taken and released it. Opened then, a transport would have no
  shutdown left to close it. Whichever of the two takes the lock first,
  the transport ends closed.
- `start()` on a transport a client has already opened lazily promotes
  it in place: it spawns the supervisor, then sets the mode, with no
  I/O and no assertion, since a client may be driving the device. On a
  started transport that is serving it returns `Ok` at once; one a
  reconnect or an unlanded stop has taken out of service is cold-started.
- `acquire` bumps the refcount and clones the cell; it runs no
  handshake. During a reconnect it hands out a session whose requests
  answer the retryable `Reconnecting`, not a shutdown error. After
  `shutdown()` it refuses with "transport has been shut down", whatever
  the refcount.
- The last release runs `on_last_disconnect` and nothing else: the poll
  task, the supervisor and the port stay up for the next client.
- `shutdown()` marks the transport unavailable, cancels and joins the
  supervisor, marks it unavailable again (an attempt that finished
  inside the join may have advertised a recovery), cancels the poll
  task, runs `Hooks::shutdown` on the conduit the slot names and closes
  it, then empties the slot and closes what its cell holds at that
  moment. It clears the reconnecting flag, writes off the safety debt
  and resets the cadence clock. The mode stays set, so a later
  `acquire` refuses and a later `start()` cold-starts, and the
  transport is retired, so a later `start_at_connect()` refuses; a
  `start()` that publishes lifts the retirement.

`shutdown()` does not close live sessions; their requests fail from
then on. It assumes the HTTP server has stopped and drained, as every
driver's has, since the serve future drops the router, its devices and
their sessions first. A request already past its checks would
otherwise wait on the command lock, which `Hooks::shutdown` releases
between its commands, and could reach the device after the final stop.

The mode is an `AtomicBool`, set only by a start, once it publishes,
and never cleared; `is_service_lifetime()` reads it.
`start`, `start_at_connect`, `shutdown`, `acquire` and the last release read it under
`acquire_lock`, which spans the whole 0→1 and the whole 1→0, so one
transition sees one mode. The reconnect attempt cannot take that lock —
`shutdown()` holds it while joining the supervisor that runs the
attempt — and reads the mode once, at its replay decision.

`Session::close().await` releases inline. Dropping a session spawns
the release on the current runtime, and with none leaves the refcount
and the cleanup undone, with a warning. A session reads its connection
through the cell, so a reconnect, which swaps the connection inside the
cell, is invisible to it; a cold `start()` publishes a new cell, and a
session from before it fails as closed until reacquired.

## Hooks

Each hook is a boxed closure, fields of `Hooks`. `handshake`,
`on_last_disconnect`, `on_cold_start` and `shutdown` take a
`&Connection<C>` and share the command lock with every session, which
is why `Connection` is public. `on_cold_start` and `while_open` are
`Option`s, `None` in `Hooks::noop()`; `on_cold_start` has
`on_last_disconnect`'s type, which `OnColdStartFn` names.

**`handshake`** runs on every open, before any session can reach the
conduit: the lazy 0→1, the cold start and every reconnect attempt, and
not on a `ServiceLifetime` `acquire` or a promotion. Its error fails
the open with nothing published. It may treat a probe as optional and
ignore its error: every open drops the wake that error raised
([The reconnect signal](#the-reconnect-signal)), and a reconnect counts
wire failures from the end of the handshake.

**`on_last_disconnect`** asserts the no-client state, what must hold on
the device while nothing is attached: for the GTi both axes halted and
tracking stopped; every other adopter's hook issues nothing. It runs on
every 1→0 (in `LazyAcquire` after the poll task is cancelled; in
`ServiceLifetime` with the poll running and the port staying open), on
every cold `start()`, on a reconnect's replacement conduit when a debt
is outstanding or, in `ServiceLifetime`, when no client was attached as
the attempt began ([An attempt](#an-attempt), step 7), and on a lazy
0→1 that pays a debt ([The no-client state](#the-no-client-state)). A
reconnect under a live client with nothing owed runs no hook: a halt is
not what a device mid-session should get.

- **Stop-class only** ([Stops and keep-alives](#stops-and-keep-alives)):
  halt an axis, stop tracking, abort an exposure; never a park, a slew,
  a cover or lamp, a power or dew toggle. It runs on start and reconnect
  paths, where [tenet 3](../workspace.md#project-tenets) permits
  stopping and nothing else.
- **It returns a verdict**, `StateAssertion::Asserted` or
  `NotAsserted`: does the state now hold on the device? The runtime
  sees a command that never reached the wire, not one the device
  answered without the state holding — a refusal, or a reply a typed
  decode above the codec rejects, as with the GTi's raw-frame codec.
  The verdict carries no reason: a refusal, an undecodable reply, the
  wrong device and a command never sent all fold to `NotAsserted`, and
  the hook logs the concrete error. `StateAssertion::and` folds several
  commands into one answer.
- **Best-effort about its own errors**: a failed request is logged in
  the hook, never propagated, and does not stop the cleanup. A panic
  unwinds through the cleanup; a guard records the stop as not landed
  ([The safety debt](#the-safety-debt)) but cannot close the conduit,
  which stays held until the next open releases it.
- **It does not clear what the handshake set up.** In `ServiceLifetime`
  the next `acquire` runs no handshake, so a cache emptied here stays
  empty until a reconnect refills it. Such cleanup goes in `shutdown`.

**`on_cold_start`** (optional) is what a service start does that the
no-client state does not. The no-client state must hold whenever
nothing is attached, so the crate asserts it at a start, at a last
release and at a reconnect alike, and for most devices that is all a
start needs: the GTi's start halts the mount, as its last disconnect
does. A device can also need something at a start that it must not get
at a release or a reconnect. `ap-mount`'s start stops motion with no
end of its own on a mount that is not parked and the tracking of a
controller that does not know where it points, and feeds the servo's
watchdog where the driver feeds it, while a goto in flight runs to its
end and a tracking mount keeps tracking; a reconnect sends it none of
that ([ap-mount.md](../services/ap-mount.md)). It puts its start work
here and keeps in `on_last_disconnect` only its no-client state.

- **Where it runs**: on every cold `start()`, a reload's included and
  the one `start_at_connect()` runs for a client's connect after the
  start at boot failed, on the conduit just opened and handshaken, after
  the no-client assertion and before the publish, so no client can have
  commanded anything it acts on. Nowhere else: not on a promotion, whose
  conduit may have a client on it; not on an `acquire` or a lazy 0→1,
  which are a client's connect and not a start; not on a reconnect, a
  release or a `shutdown()`.
- **What it sends**: inquiries, stop-class commands and keep-alives
  ([Stops and keep-alives](#stops-and-keep-alives)).
- **It returns a verdict** and is best-effort about its own errors, as
  `on_last_disconnect` is. A command of it that failed on the wire, or
  a `NotAsserted`, fails the start, closing the conduit with nothing
  published, in the [startup gate](#the-startup-gate)'s two wordings
  with "the cold-start state" for "the last-disconnect state". A panic
  in it unwinds out of `start()` with nothing published and drops the
  conduit, which nothing else holds yet.
- **It records no debt.** The debt is the no-client state's, which the
  assertion before it has already paid or left owed. A start that fails
  here publishes nothing, a driver's `build()` fails the process on it,
  and the next cold start runs the hook again.
- **With none**, a cold start is the startup gate alone. None of the
  eight adopters sets one.

**`shutdown`** runs once per `start()`/`shutdown()` cycle, in
`ServiceLifetime` only, with the supervisor joined and the poll task
cancelled so neither races it. Its outcome is not read: a stop it does
not land is answered by the next cold start. A panic in it leaves the
conduit in the slot, where the next open closes it.

**`while_open`** is the poll task. Its future is built before the
publish, so a panic building it leaves nothing published, and spawned
after. Its lifetime is the transport's, not a session's: it runs across
client disconnects in `ServiceLifetime`, and is cancelled before the
conduit it polls closes — at the lazy 1→0, at `shutdown()`, at each
reconnect attempt (and spawned again on the replacement) and before an
open over a conduit left behind. Cancelling joins it for up to 5 s,
then aborts it; a teardown abandoned mid-join aborts the task it took.

- `WhileOpen::request` goes straight to the connection, past the
  reconnecting and debt checks a session's request makes, and a
  replacement's poll task is spawned before the safety replay. A poll
  body therefore sends only what cannot undo a stop: inquiries,
  stop-class commands and keep-alives
  ([Stops and keep-alives](#stops-and-keep-alives)). The checks it goes
  past keep a client's command off a device whose stop is not
  confirmed, because such a command can set it moving again; a stop or
  a keep-alive cannot, and one that lands before the replay, or while a
  debt stands, leaves the device no less stopped. Every poll in the
  workspace but `ap-mount`'s only inquires. `ap-mount`'s also stops
  tracking where its guard or an uninitialized controller calls for it,
  and feeds the servo's watchdog: safety work that runs whether or not
  a client is attached, which only the poll does
  ([ap-mount.md](../services/ap-mount.md)).
- What a poll sends is the driver's to confirm. The crate keeps no debt
  for it, and a poll's stop that fails on the wire raises the reconnect
  signal as any request does.
- No poll runs from the cancel at an attempt's start until an attempt
  succeeds and respawns it, so a poll that feeds a device's watchdog
  stops feeding it for the length of an outage: the case a watchdog
  exists for.
- Its liveness is its own: a body that returns or panics just stops,
  and the transport goes on reporting itself available. Treating a dead
  poll task as a transport failure would cycle the port for a bug the
  respawned task repeats, and on Windows that cycle meets the
  `Access is denied` of a port reopened too soon. A stale cache is the
  lesser failure; a hook that must survive its own failures handles
  them in the body and exposes its staleness.

### Stops and keep-alives

Three hooks reach the device on paths where
[tenet 3](../workspace.md#project-tenets) permits stopping and nothing
that actuates. Beside inquiries, each may send:

| Hook | Stop-class commands | Keep-alives |
|---|---|---|
| `on_last_disconnect` | Yes | No |
| `on_cold_start` | Yes | Yes |
| `while_open` | Yes | Yes |

**Stop-class** commands end motion or work in progress: halt an axis,
stop tracking, abort an exposure. Whether a command is one is judged
against the device's state as the hook last read it, not by its name.
On a GTO controller a quit stops both axes and also ends a park, which
starts the mount tracking, so a quit is stop-class to an unparked mount
and actuation to a parked one; a hook whose command's class depends on
the state reads the state first.

A **keep-alive** moves nothing: it renews, or starts, a countdown the
device keeps on its own, at whose end the device stops itself in place,
as a GTO servo's watchdog parks the mount where it stands when its
action is set so. Renewing it changes nothing the device does now, and
letting it lapse is what makes the device act, by the device's own
design; starting it schedules a stop in place and nothing else. A
command that renews a countdown ending in anything else, a slew to a
park position for one, is not a keep-alive, and a driver that cannot
tell what its device's countdown ends in sends none. A keep-alive that
starts a countdown may open with the write that sets what the countdown
ends in, when that write sets it to a stop in place: the pair, the
write and then the start, schedules a stop in place and nothing else,
so it is one keep-alive, as `ap-mount` arms the servo's watchdog with
its action set to In Place. The same write on its own, or setting any
other ending, is a write of the device's settings.
`on_last_disconnect` sends none: the no-client state is a state to
assert, and renewing a countdown is the poll's, which runs whether or
not a client is attached.

Nothing else goes out from these three: not a slew, a park, a cover or
lamp, a power or dew toggle, a guide pulse or a write of the device's
settings but the one that opens a keep-alive, each of which tenet 3
leaves to an operator or a workflow.

## The command lock

`Connection` owns the boxed `FrameTransport` behind a mutex, the
command lock. Every request on a conduit — sessions, the poll task, the
hooks — holds it for its whole exchange, so one exchange is on the wire
at a time and the device has one command outstanding.

An exchange that has the lock runs to its reply whether or not its
caller still waits: the caller takes the lock, and the exchange runs on
a task of its own that reads the reply and discards it if the caller
has gone, as when an HTTP client hangs up. The protocols here carry no
tag a later reader could match a reply by, so an exchange dropped with
its caller would leave its reply on its way to the next request, past
that request's discard, which drops only what has arrived, and that
request's own reply would be left to the one after. The cost is that
the next request waits one round trip, or one read timeout. An exchange whose silence is the answer runs on past
its bound until the line is quiet, for the same reason
([Silence and late replies](#silence-and-late-replies)). A request
still queued for the lock sends nothing when its caller goes; a panic
in the exchange reaches the caller.

Under the lock an exchange encodes the command (so a codec's state is
not changed by a request still queueing), discards buffered input if
the codec asks, writes the frame, and reads replies of the command's
shape until one decodes and matches or the skip budget runs out.

### Codec contract

- **The transport reads replies; the codec writes terminators.** The
  `FrameTransport` splits the stream into frames — up to a terminator on
  serial and TCP, one datagram on UDP — and reads a reply of another
  shape where the codec declares one ([Reply shapes](#reply-shapes)).
  `encode` returns the whole frame, any terminator included (`\r` for
  Sky-Watcher, `}` for `qhy-focuser`'s JSON), written verbatim; `decode`
  receives what `recv_frame` returned, terminator included.
- **`reply` and `decode_reply`** (defaults: one frame, and `decode` of
  what was read) declare a command's reply shape and decode what came
  back, silence included ([Reply shapes](#reply-shapes)). A codec whose
  every reply is one frame implements neither.
- **`matches` and `max_skip`** (defaults: true, and 0) skip unsolicited
  frames: up to `max_skip` frames that do not match are read past, and
  then the request fails with `SkipExhausted`. `qhy-focuser` matches a
  reply's index to its command and skips up to 5 position frames a
  moving focuser pushes. Both apply to a reply that was read; silence,
  a late reply and a command with no reply end the exchange as they
  are.
- **`discard_before_send`** (default true, for every command) runs
  `FrameTransport::discard_input` just before the command's frame goes
  out. Nothing waiting then can be the command's reply, since the
  device has not yet seen the command. On a device that sends nothing
  unasked, what waits is what an earlier exchange left on the line: the
  second of two frames a garbled reply came as, or a reply that came
  after its exchange had failed. Left there, it would answer the next
  request, whose own reply would answer the one after, every exchange
  one late with a frame always waiting, so no read ever timed out to
  end it. On a device that streams frames unasked, what waits is a
  frame that landed first, which would read as the reply and, after a
  write, show the state before it. The discard never waits, so it costs
  an exchange one read that finds nothing; a codec answers `false` for a
  command that must read what waits. A frame
  starting after the discard can still precede the reply, and the skip
  budget covers it only where `matches` tells it apart, so a driver
  confirms a readback that does not show its write. On the Gemini hub,
  which streams a status frame every 3 s, a frame starting some 65 ms
  after a set was measured showing the state before it
  ([its design doc](../services/gemini-powerbox-adv3-driver.md)). A
  failed discard is a wire failure.
- **`skip_undecodable`** (default false) skips, under the same budget,
  a frame that fails to decode while a command the codec names waits.
  By default such a frame is the device's garbled answer and the
  request fails at once, rather than waiting out a timeout for a reply
  that has come. A codec names a command better left to its timeout:
  the Gemini hub's identity query, the first request after the port
  opens and one whose timeout draws a retry. Each skip is a `debug!`
  event with the frame's bytes.
- **`Clone`**: each conduit gets its own codec, shared by its
  exchanges. A codec carries the driver's configuration it needs, the
  bound of a silence that answers among it.

### Reply shapes

Every adopter's device answers each command with one frame, and the
transport reads it up to the terminator or as one datagram. A GTO
mount controller answers in five shapes, and two of them have no
terminator to read to; one reply is no reply at all. So a codec
declares, per command, the shape of what comes back, and the transport
reads that.

`Codec::reply(&cmd)` returns a `ReplySpec`:

- **`ReplySpec::Nothing`**: the device sends nothing back, and the
  exchange ends when the frame is written. Written means handed to the
  OS, on a serial port and a socket alike, so a driver that must know
  such a command landed reads the state back.
- **`ReplySpec::Expect { shape, silence }`**: a reply of `shape`, with
  `silence` saying what no reply means. `ReplySpec::FRAME`, one frame
  whose absence is a failure, is the default (`ReplySpec::default()`)
  and every adopter's only reply.

`ReplyShape` is one of:

- **`Frames(n)`**: `n` frames in a row, read as one reply: up to the
  terminator `n` times on a stream, `n` datagrams on UDP.
- **`Bytes(n)`**: exactly `n` bytes with no terminator.

`Frames(0)` and `Bytes(0)` read nothing and are a `Read` of no bytes.
- **`FirstDecides { alone }`**: the first byte decides the rest. A byte
  listed in `alone` is the whole reply; any other begins a frame that
  runs to the terminator.

`Silence` is one of:

- **`Failure`**, the default: no reply within the transport's read
  timeout is `TransportError::Timeout`, a wire failure, as it is for
  every adopter.
- **`Answer { after, settle }`**: no first byte within `after` is the
  device's answer. The exchange then waits for the line to stay quiet
  for `settle` before it ends
  ([Silence and late replies](#silence-and-late-replies)).

What came back reaches `Codec::decode_reply(&cmd, reply)` as a
`Reply<'_>`: `Read(bytes)`, `Nothing`, `Silent`, or `Late(bytes)`, the
bytes borrowed from the exchange's buffer and `Reply::bytes()` giving
them, none for `Nothing` and `Silent`. Its default hands `decode`
those bytes; a codec that declares only `ReplySpec::FRAME` never
receives `Nothing` or `Silent`. `Read` holds what the shape read,
terminators included, the `n` frames of `Frames(n)` back to back; what
each outcome means is the protocol's.

The GTO command language
([the command set](../references/astro-physics-gto-command-set.md))
maps onto it so. Which command has which shape is
[`ap-gto-protocol`](ap-gto-protocol.md)'s, a pure crate with no
dependency on this one, and `ap-mount`'s codec turns that crate's shape
of each command into a `ReplySpec`.

| What the controller sends | Commands | `ReplySpec` |
|---|---|---|
| One `#`-terminated frame | `:GR#`, `:GOS#`, `:CMR#` | `ReplySpec::FRAME` |
| Two `#`-terminated frames | `:SC` | `Expect { shape: Frames(2), silence: Failure }` |
| One character with no terminator | `1` to `:Sr`, `:Sd` and the site and time writes | `Expect { shape: Bytes(1), silence: Failure }` |
| Nothing | `:Q#`, `:RT9#`, the pulses, `:KA#`, `:PO#` | `Nothing` |
| `0` alone; `1` and a reason to `#`; or nothing, a refusal | `:MS#` | `Expect { shape: FirstDecides { alone: b"0" }, silence: Answer { after, settle } }` |

`FrameTransport::recv_reply(spec, buf)` reads one reply into `buf` as
the spec describes and returns which of the four outcomes it was, as a
`Reply` borrowing `buf`. The exchange does not call it for
`ReplySpec::Nothing`, which ends at the write; a transport answers
`Nothing` there without reading. Its default treats each frame
`recv_frame` returns as one unit of reply: `Frames(n)` is `n` units,
`Bytes(n)` one unit of exactly `n` bytes (another length is
`Framing`), `FirstDecides` one unit, and under `Answer` the first unit
is awaited for the shorter of `after` and the read timeout, a
`Timeout` from `recv_frame` within that wait being the same silence,
and the settle reads units. The default cannot see the transport's
read timeout, so its settle's bound is `settle` plus
`DEFAULT_IO_TIMEOUT`. That is right for a datagram transport, so
`UdpFrameTransport` takes it as it is, and for a test double that
scripts whole replies, so every driver's mock serves every shape
unchanged. Under `ReplySpec::FRAME` the default is a plain
`recv_frame`, the exchange every adopter has. A byte-stream transport
overrides it, as `SerialFrameTransport` does: it reads the shapes byte
by byte, the first byte awaited for `after` under `Answer`, and each
unit of the reply, a frame of `Frames(n)` or the whole of `Bytes(n)`
and `FirstDecides`, within one read timeout, its first byte included
under `Failure`. Under `ReplySpec::FRAME` with no filler that is what
`recv_frame` reads, within the same timeout. The size guard applies to
each frame of `Frames(n)` alone.

A transport whose device's TCP server adds bytes between replies takes
them as **reply filler**: `SerialFrameTransport::with_reply_filler`
names bytes that never begin a reply, and the transport drops them
where a reply's first byte is awaited, before each frame of
`Frames(n)` included, and nowhere inside a reply. The terminator is
never filler, so an empty frame stays a frame. `recv_frame` itself
drops none: the exchange reads only through `recv_reply`. The default
is none,
which leaves every adopter's read as it is. The GTOCP4 adds a line feed
after its replies over TCP, as INDI's driver records ("When using a tcp
connection, the GTOCP4 adds trailing LF to response",
`drivers/telescope/lx200ap_v2.cpp` at `a12061d2` of
<https://github.com/indilib/indi>), and INDI drops a line feed that
arrives as the first byte of a read (`libs/indicore/indicom.c`,
`tty_clr_trailing_read_lf`, at the same commit). Dropping it in the
transport rather than the codec is what the shapes need: a `Bytes(1)`
or `FirstDecides` read cannot tell a line feed from its byte unless it
is dropped before the reply begins, a silence that answers must not end
on the line feed of the reply before it, and one codec then serves the
controller over TCP and over serial alike. Whether the line feed
follows every reply or only the `#`-terminated ones, the filler drops
it where the next reply begins.

### Silence and late replies

A silence that answers is an answer, not a wire failure. No first byte
within `after` makes the reply `Silent`: no wire failure is counted, no
reconnect signal raised, no skip spent. A closed or reset stream within
the bound is not silence: it is `Eof` or `Io`, a wire failure like any
other. `Silent` says the device sent nothing, not that it heard the
command, so on a link that has died without a close it is what a
silence-bounded command reads; a driver confirms what a silence means
with a request whose silence is a failure, and on a dead link that
request fails and wakes the supervisor. How long `:MS#`'s silence
lasts before it is a refusal, and how a refusal is confirmed against a
status read that can lag the slew, are `ap-mount`'s
([ap-mount.md](../services/ap-mount.md)). The crate sets no default
for `after` or `settle`: a silence that answers is a fact about one
command of one protocol, and its codec carries both.

A reply can still come after the bound, and the protocols here carry no
tag to tell it from the next command's. So a silence-bounded exchange
does not release the line at its bound. It keeps the command lock and
**settles** the line: it reads until no byte, filler included, has
arrived for `settle`. Bytes that arrive meanwhile are a late reply, and
the exchange answers `Late` with them, filler dropped from their start;
none, or filler alone, and it answers `Silent`. Either way the line is quiet when the
lock is released, and the next exchange starts on a clean stream. This
is [the command lock](#the-command-lock)'s rule, an exchange runs to
its reply, for a reply that may or may not come: the exchange runs
until none can still be on its way, whether or not its caller waits.
What a late reply means is the protocol's: a late `0` to `:MS#` is a
slew the controller accepted after all. A silence can answer only on a
device that speaks when asked and not otherwise: one that streams
frames unasked, as the Gemini hub does, never leaves a quiet line to
settle on.

The stream resyncs on three levels:

- **The settle**, above, keeps what arrives late from reaching the next
  exchange. A line that will not go quiet within `settle` plus one read
  timeout fails the exchange with `Framing`, a wire failure, and so
  does a late reply longer than the transport's `max_frame_size`: the
  supervisor closes the conduit and opens a fresh one, whose stream is
  empty. That is the resync of last resort, the one every adopter has
  for a reply that never came.
- **`discard_before_send`**, by default before every command, drops
  whatever arrived between exchanges. On a device that sends nothing
  unasked, anything waiting before a send is a late reply, a stray line
  feed, noise or the rest of a garbled reply, never a frame the device
  meant. It is what keeps an exchange's failure from lasting: a reply
  that does not decode or does not match fails its own request, and
  what it left on the line is dropped before a later request goes out.
  The discard drops only what has arrived, so a frame still arriving
  then, the rest of a reply whose first frame failed its request with
  the next request sent straight after, answers that request, and
  requests sent back to back can each read the reply before their own.
  The first request after the line has gone quiet reads its own reply.
  Codec errors and an exhausted skip budget therefore raise no
  [reconnect signal](#the-reconnect-signal), however many follow one
  another: a reopened conduit would give the first request after it the
  clean line the first request after a pause already has.
  The discard reads the stream dry rather than flushing a tty queue, so
  it works on a socket as on a port. INDI's LX200 and AP drivers flush
  with `tcflush` after each reply, and INDI's `setCalenderDate` reads
  `:SC`'s second frame rather than flushing it because the flush
  "doesn't seem to work correctly on sockets"
  (`drivers/telescope/lx200driver.cpp` at `a12061d2`). A datagram
  transport has nothing to read dry: `UdpFrameTransport` keeps the
  no-op `discard_input`, so on UDP a datagram that waits, a duplicate
  or one that came after its read timed out, is read as the next
  reply.
- **The device's own buffer** is the codec's: a codec that prefixes
  each frame with its device's buffer-clear character, the GTO's `#`,
  which INDI's AP driver sends before most of its commands
  (`drivers/telescope/lx200apdriver.cpp` at `a12061d2`), writes it as
  part of the frame.

A reply that comes after the line has settled, and after the next
exchange's discard, reaches that exchange, and nothing in the crate can
tell it from that exchange's reply. A codec whose decode checks its
reply's shape fails that exchange rather than misreading it, and the
driver's choice of `after` and `settle`, against the controller's
measured latency, keeps such a reply out of reach.

`FirstDecides` reads the reason after a `1` to its terminator rather
than the first byte alone. INDI's `:MS#` reads one byte, treats none
within five seconds as an error and flushes the reason (`Slew` in
`drivers/telescope/lx200driver.cpp` at `a12061d2`); on a stream that
cannot be flushed, that reason would answer the next read.

### Bounded I/O

Every `send_frame`, `recv_frame`, `recv_reply` and `discard_input` must
complete or fail in bounded time, whatever the device does. Closing a
conduit takes the command lock, so an operation that can block forever
blocks the reconnect and the shutdown that need the port; timing out
the lock instead would leave the handle open, the thing being released.
Both transports here wrap each send and receive in a
`tokio::time::timeout` (`DEFAULT_IO_TIMEOUT`, 5 s, unless the factory
sets one), and the serial discard never waits. A close waits out the
exchange on the wire and every one queued ahead of it on the lock, each
bounded by the write timeout plus `max_skip + 1` replies: a read
timeout for each frame of a reply, and for a silence that answers,
`after` for its first byte and, when none comes, `settle` plus one read
timeout for the settle. At `shutdown()`, with the server drained and
the poll task cancelled, that is at most one; a reconnect's close can
find several sessions queued behind a silent device.

Each frame is a `trace!` event under
`RUST_LOG=rusty_photon_shared_transport=trace`, with bytes outside
printable ASCII (and `\`) escaped as `\xNN` so a frame cannot drive a
terminal, capped at 256 bytes, unredacted. A silence that answers is a
`trace!` event naming its bound, and a late reply a `debug!` event with
its bytes. So is a reply that fails its request: one that does not
decode, with the codec's error, and the last of the frames that do not
match, the one that exhausts the skip budget. The error a driver logs
names the field that failed, and the frame behind it is then at hand at
`debug` without wire tracing.

## The no-client state

The state `on_last_disconnect` asserts must hold whenever nothing is
attached, and a device does not forget what it was doing when the
driver does. Three gates keep a client from commanding a device whose
stop is not confirmed.

### The startup gate

A cold `start()` runs `on_last_disconnect` on the conduit it has just
opened and handshaken, before publishing it — every time, not only when
a stop is recorded as owed. A reload builds a new `SharedTransport`, so
the instance that would remember an unlanded stop is gone; a process
restart keeps nothing; and the device goes on doing what it was doing.
A start that assumed it idle could hand its first client a mount in
motion. Nothing is published and the refcount is zero, so no client can
have commanded anything the assertion undoes. A promotion does not
assert: its conduit is live and may have a client on it.

A failed assertion fails the start and closes the conduit, freeing the
port for the next try. A command that did not complete on the wire
moved the connection's failure counter: "the last-disconnect state did
not land on the fresh conduit". A `NotAsserted` verdict with no wire
failure is the hook's word alone: "… was not asserted on the fresh
conduit and no request failed on the wire; see the hook's own log for
the cause". The first says the link failed under the hook; the second
names no cause, since the verdict carries none.

The assertion records the stop as owed before the hook runs and as paid
once it lands. A first cold start that fails leaves the transport lazy,
and without that record a caller that handled the error and called
`acquire()` would find nothing owed and get a session on a conduit
whose state was never asserted.

A driver's cold-start hook runs next, on the same unpublished conduit
([Hooks](#hooks)). Both must land for the start to succeed, and a
failure in the second is worded for "the cold-start state". The
no-client assertion keeps its place and its bookkeeping, so what this
gate guarantees, the no-client state asserted at every cold start
before anything is published, holds with a cold-start hook and
without.

### The safety debt

The debt is a pair of counters, incurred and paid, outstanding while
they differ. It is incurred by a last-disconnect hook whose commands
failed on the wire or whose verdict was `NotAsserted`, in either mode;
by a guard when that hook panics; and by every assertion on a fresh
conduit, before its hook runs. An assertion that lands pays the
incurred count it covered. A flag would not do: a payer cannot hold the
cleanup out while it replays, and a cleanup whose stop fails meanwhile
moves the incurred count past what the replay covers, so its debt
survives the payment, where a flag would be cleared and lose it.

An outstanding debt is replayed on the next conduit whether or not a
client has attached — by a reconnect, the next lazy 0→1, and a cold
start in any case. It is about the device, not about who is connected,
and a client that arrived after the failed stop cannot have commanded
anything, because requests are refused while it stands. `shutdown()`
writes it off: carried into a later `start()`, which publishes a fresh
conduit and clears the reconnecting flag, it would fire a stale halt at
the first reconnect, under a live client. A stop lost at shutdown is
answered by the next cold start's assertion.

In `ServiceLifetime`, a last release whose stop did not land also takes
the transport out of service at once (reconnecting set, available
cleared) and wakes the supervisor to replay it. The wake matters for a
stop the device refused: that request completed, so nothing else raised
one. `LazyAcquire` closes the conduit there anyway, and a reconnecting
flag would strand later requests on a retry no supervisor makes.

Neither the cold-start hook nor anything the poll sends touches the
debt: a start whose hook fails publishes nothing, and what a poll sends
is the driver's to confirm.

### The request gate

`Session::request` refuses with `TransportError::Reconnecting` while
the reconnecting flag is set or a debt is outstanding, reading the debt
itself. `is_serving()` answers the same question without a request
([The device side](#the-device-side)). The flags publish the debt and can briefly disagree with it: a
1→0 landing as a recovery is advertised records its debt and takes the
transport out of service, and the advertisement, which cannot take
`acquire_lock`, can write healthy flags over that. The request checks
both again after taking the conduit from the cell, so one let through
before a reconnect cannot go out on the replacement that reconnect is
about to assert the stop on. A transition beginning after that can let
a request out
on the conduit it is closing: a command on the way into a teardown,
followed by a replay on the replacement. An unavailable transport not
reconnecting answers "transport has been shut down" in
`ServiceLifetime`, and in `LazyAcquire`, where a failed reconnect
closed it, "transport is closed; it reopens once every session is
released".

The poll's requests go past this gate. What keeps that safe is what a
poll may send ([Stops and keep-alives](#stops-and-keep-alives)): the
gate holds back a client's command, which could set the device moving,
and a poll sends nothing that could.

### The publish gate

A successful reconnect is advertised — available set, then reconnecting
cleared, so a racing request sees `Reconnecting` and never the terminal
error — only if no debt is outstanding, and the debt is read again after
the flags are written; if it moved, the advertisement is withdrawn in
reverse order and the supervisor comes back to replay. The re-read is
sound because a cleanup increments the debt before it touches either
flag, all `SeqCst`, so any flag write the advertisement overwrote is
one whose increment the re-read sees.

## Reconnect

The supervisor owns recovery. It exists in `ServiceLifetime` only,
from `start()` to `shutdown()`, and waits on its cancellation, the
[reconnect signal](#the-reconnect-signal) and a tick at the reconnect
interval. A signal sets reconnecting and clears available, so clients
are refused at once. On any wake with reconnecting set, it waits until
an interval has passed since the last attempt from either entry point,
checks again (a manual attempt may have recovered the link), and runs
one attempt; an outage's first attempt runs at once unless one ran
less than an interval ago.

The interval is `DEFAULT_RECONNECT_INTERVAL`, 5 s, which no driver
changes: a brief unplug recovers in one or two attempts, and a device
left off is not reopened needlessly. `set_reconnect_interval` raises
anything under `MIN_RECONNECT_INTERVAL`, 50 ms, to it with a warning:
zero would make a dead device a busy loop against the hardware. The
floor holds however the wake came, because an attempt whose own
requests fail raises the signal from inside itself, and without it the
next attempt would cycle the port as fast as it opens.

Each attempt runs as a task, so a panic in a hook it awaits is a failed
attempt, not the end of the one task that retries. An outage is logged
once however long it lasts: a warning at its first failed attempt, with
the retry interval; `debug!` for each later one; and
`info!(failed_attempts, "transport link recovered")` when an attempt
succeeds after that warning. A link that recovers on its first attempt
was never warned about and logs its recovery at `debug!`. A device off
for the day fails over ten thousand attempts in sixteen hours at 5 s,
and staying down is not news.

### An attempt

Attempts are serialised. One attempt:

1. stamps the cadence clock and notes whether the refcount is zero,
   which settles the no-client replay: a client arriving later cannot
   command anything until the attempt returns;
2. cancels the poll task and closes the conduit being replaced
   ([Giving the port back](#giving-the-port-back));
3. opens a fresh conduit and handshakes it in isolation, while sessions
   are refused;
4. builds the poll future, catching a panic, which fails the attempt
   and closes the replacement;
5. swaps the replacement into the cell under the slot lock, only if
   that cell is still the slot's — after a teardown emptied the slot,
   the replacement is closed and the attempt fails;
6. spawns the poll task on it;
7. replays `on_last_disconnect` if a debt is outstanding, in either
   mode, or in `ServiceLifetime` if the refcount was zero at step 1,
   and never the cold-start hook, which is a start's alone;
8. commits, or fails, closing the replacement and cancelling its poll
   task, if a request failed on the wire since the handshake, the
   replay said `NotAsserted`, or a debt is outstanding once the replay
   is paid — a 1→0 can land anywhere in the attempt and run its hook
   on this conduit.

The supervisor then advertises the recovery through
[the publish gate](#the-publish-gate). The respawned poll task is
outside the checks: its first request may land either side of them,
and a failure there raises the signal like any other.

### Giving the port back

An attempt closes the old conduit before opening the new one. A Windows
COM port refuses a second open while the process holds the first
handle, so opening first would make the open that should release the
old handle the one that fails, attempt after attempt. Closing first
loses nothing: the transport is already out of service.

`Connection::close` closes explicitly rather than waiting for the last
`Arc<Connection>` to drop: the holders at that moment — live sessions,
an aborted poll task — are not something a reconnect or shutdown can
bound, and on Windows the handle outlives the drop besides
([Opening a serial port](#opening-a-serial-port)). It takes the command
lock, so an exchange in flight finishes first, and drops the stream
under it, so a second closer cannot see the conduit gone and reopen the
port while the first is still dropping it. Later requests on that
connection fail as closed. A cold start and a lazy 0→1 apply the rule
to what an earlier lifecycle left: before they open, they take and join
the supervisor, cancel the poll task, reset the cadence clock and close
any conduit in the slot. A conduit nothing else holds yet, one whose
open fails before the publish, may be dropped instead.

### The reconnect signal

Each `SharedTransport` has one `Notify`, attached to every connection
it builds. A request whose send, receive or discard fails on the wire
counts a wire failure and fires it; one that found the conduit closed
counts one without firing, a closed conduit being where a teardown
leaves things; a codec error or an exhausted skip budget does neither,
because the device answered, and what such a reply leaves on the line
the discard of the first exchange after the line has gone quiet drops
([Silence and late replies](#silence-and-late-replies)), as a reopened
conduit would. A `ServiceLifetime` 1→0 whose
stop did not land fires it too.
In `LazyAcquire` nothing listens.

`Notify` keeps one permit, so a wake raised before the supervisor waits
still counts, and every open drains it: before a cold open, where
anything pending is an earlier lifecycle's, and after every handshake,
where a probe the handshake ignored would otherwise wake a supervisor
to tear down the conduit it just accepted. The drain relies on
`Notified::enable` consuming a stored permit, which a unit test pins.

### `reconnect_now`

`SharedTransport::reconnect_now` runs one attempt and returns its
result. It is a test hook behind the `test-util` feature, which
production builds do not compile: nothing joins the attempt it starts,
so a teardown cannot wait it out, and the attempt can publish a
conduit, respawn a poll task or advertise the transport after
`shutdown()` has torn the lifecycle down. The crate's tests reach it
through a dev-dependency on the crate itself, and Bazel builds them
against a `testonly` twin of the library with the feature on
([testing.md](../skills/testing.md) §6.13, "A Test-Only API Is a
`test-util` Feature").
A failed manual attempt with no supervisor clears the reconnecting
flag, leaving a closed conduit for the next 0→1 to reopen.

### What a teardown does not reach

`shutdown()` gives the supervisor 5 s and then aborts it, which does not
stop an attempt task it was awaiting. An attempt wedged in `open()` or
a hook outlives the teardown and can hold the port the next lifecycle
wants. If it publishes before `shutdown()` empties the slot,
`shutdown()` closes the replacement; after, it finds the slot empty and
closes its own. Reaching it would need its handle in lifecycle state,
and only an attempt that does not yield for the whole join gets here,
such as a synchronous open that hangs.

## Opening a serial port

`open_serial_port(port, baud_rate)` is the one place a serial port is
opened, and every driver's serial factory calls it. It opens
`tokio_serial::new(port, baud_rate)` in async mode with serialport's
defaults: 8 data bits, no parity, one stop bit, no flow control, DTR
left alone, and exclusive on Unix. A device that needs a modem line
gets it from its factory on the opened stream, as `dsd-fp2` raises DTR.
The builder sets no timeout: the transport's per-operation timeouts are
the deadline, and a port-level timer too would give two answers to
which fired. An open error becomes `TransportError::Open` carrying the
`tokio_serial::Error` itself, so the cause survives as its source.

The open is retried on a ladder of 20, 50, 100 and 200 ms — five
attempts, under half a second of waiting — each failure a `debug!` that
names no cause, since the ladder runs on every open error. It exists
for Windows, where reopening a port this process has just closed (the
supervisor after a USB glitch, a reload rebuilding the service) races
the close: `tokio-serial` drives a COM port through mio's named-pipe
type, which holds the handle in a refcounted cell, and dropping the
stream cancels the pending overlapped read but keeps a reference for
the cancellation's completion packet. `CloseHandle` runs only once the
reactor processes it, so a reopen in the same breath finds the port
held: `Access is denied`. On rig2 a reload of `upbv2-driver` was
refused this way 200 µs after its previous iteration had released the
port
([issue 1222](https://github.com/rusty-photon/rusty-photon/issues/1222)).
No API waits for the handle to go, and each sleep parks the runtime,
which lets the reactor run, so the first delay normally does the work.
A port another process holds fails with the OS's error half a second
later. Unix closes at drop.

### Writing without a flush

`SerialFrameTransport::send_frame` writes with `write_all` and does not
flush. On Unix `tokio-serial`'s flush is a `tcdrain(2)` that blocks
until the UART has sent the bytes, synchronously inside one poll, where
`tokio::time::timeout` cannot preempt it, so a USB-CDC port whose
firmware never services its endpoints — a bus-powered adapter in front
of an unpowered device — would wedge the write forever. Without the
flush, a device that never answers is caught by the read timeout.

`recv_frame` reads up to and including the terminator and fails with
`Framing` as soon as a frame would pass `max_frame_size` without one.
`discard_input` drops what the `BufReader` holds, then reads the stream
dry without waiting — each read polled once, the first `Pending` ending
it — for at most 16 frame-sized reads, so a device streaming faster
than the drain cannot hold it there.

### UDP

`UdpFrameTransport` wraps a `connect()`ed `UdpSocket`: one datagram per
`send_frame` and per `recv_frame`, so a protocol that requires one frame
per packet keeps it by construction. A frame over `max_frame_size` is
refused before sending, and a short send is an error. It serves every
reply shape through `recv_reply`'s default, a datagram being one unit
of reply ([Reply shapes](#reply-shapes)).

## Opening a TCP connection

`open_tcp_stream(host, port, connect_timeout)` opens a connection to a
device whose command port is a TCP byte stream, as `open_serial_port`
opens a port, and a TCP factory wraps the `tokio::net::TcpStream` it
returns in
`SerialFrameTransport`, which is generic over any
`AsyncRead + AsyncWrite` stream. A transport of its own for TCP would
repeat the framing, the size guard, the discard and the reply shapes,
for a stream that differs from a serial port only in how it opens and,
on the GTOCP4, in the line feed the [reply filler](#reply-shapes)
drops. What is TCP's lives in the opener:

- **Resolution on every open.** `host` is a name or an address literal,
  resolved through the operating system's resolver
  (`tokio::net::lookup_host`) on each call, so a reconnect follows a
  controller whose address has changed, and an mDNS `.local` name
  resolves wherever the host's resolver does. The addresses are tried
  in the order returned until one connects.
- **One bound for the whole open.** `connect_timeout` bounds the
  resolution and every connect together, and at its end the open fails
  with `TransportError::Open`, an `io::ErrorKind::TimedOut` naming the
  bound. Without it, a connect to a host that drops the SYN waits out
  the OS's retries: a start against an unreachable controller could not
  fail the process until they ran out, and each reconnect attempt would
  take as long. The connect yields while it waits, so a teardown's
  abort of the attempt reaches it either way. A refused connection, an
  unreachable network and a name that resolves to nothing are `Open`
  errors at once, carrying the last address's error, or `NotFound` for
  no address at all. There is no retry ladder: the
  serial ladder is for a Windows COM handle still closing, which a
  socket does not have, and the supervisor's interval is the retry.
- **`TCP_NODELAY` is set.** Command frames are a few bytes, and Nagle's
  algorithm (RFC 896) holds a small segment back while an earlier one
  is unacknowledged. After a command with no reply nothing carries the
  device's acknowledgement back but its delayed ACK, which RFC 1122
  allows up to 500 ms, so the next frame, a park after a tracking stop
  for one, would wait that long. With the option set, each frame goes
  out when it is written.
- **No keepalive.** A poll's reads find a dead peer within a read
  timeout of the next one, and keepalive would add nothing a poll does
  not already do.

A connection is a conduit like a port, and its failures take a port's
paths ([Reconnect](#reconnect)):

- **A reset**, from a controller that restarted and no longer knows the
  connection, fails the next read or write with `ConnectionReset` or
  `BrokenPipe`: `TransportError::Io`, a wire failure, which raises the
  reconnect signal. The supervisor cancels the poll, closes the
  conduit, resolves and connects afresh, handshakes and replays as for
  any conduit. A setting the device keeps per connection is restored by
  the handshake, which runs on every open.
- **An EOF**, from a controller that closed its end, is
  `TransportError::Eof` on the next read, the same wire failure. Within
  a silence bound or a settle it is still `Eof`, never silence: silence
  is no bytes on a live stream.
- **A half-open connection**, to a controller that lost power or behind
  a cable that came out, with no FIN or reset, takes writes into the
  OS's send buffer and answers no read. A request with a reply fails at
  its read timeout, a wire failure as a silent serial device's is; a
  command with no reply completes, and a silence-bounded one reads
  `Silent`, which is why a driver confirms both with a request that has
  a reply ([Silence and late replies](#silence-and-late-replies)). A
  controller that comes back answers the next segment with a reset.
- **Closing** drops the stream. The supervisor closes before it opens,
  as for a port ([Giving the port back](#giving-the-port-back)); a
  client socket holds nothing a new connection needs, so the order
  costs nothing here.

## Stamped values

A caller stores what its request brought back after its turn on the
wire ends, outside the lock, so two stores can land in the opposite
order to their reads: a poll slow to run again stores the frame it read
just before a write after the write's readback, and puts the old value
back. `ReadStamp::admit(read_at)` accepts a value unless the held one
was read strictly later, and only then moves the stamp; a read at the
held instant is accepted, so reads on a paused test clock store in
turn.

`Stamped<T>` is a value and its stamp in one: the value is private and
`offer(value, read_at)`, which says whether it stored, is the only way
in. `T = Option<_>` keeps "never read" apart from "read, and absent"; a
bare `ReadStamp` is for answers that move the stamp with no value.
Stamps are monotonic `tokio::time::Instant`s, and exchanges on one
connection never overlap, so a stamp from the exchange is in wire
order. Which driver keeps what, and which instant dates a value:
[workspace.md § Values that carry their time](../workspace.md#values-that-carry-their-time).

## Wire timing

`request_timed`, on `Session`, `WhileOpen` and `Connection`, returns a
`WireTiming` with the response: three `tokio::time::Instant`s, all
taken inside the command lock, so time queued behind other callers is
in none of them.

- `sent_at`, just before the frame is handed to `send_frame`, after its
  trace event. A busy host can delay the write but not move the stamp
  from it: whatever comes between makes it early, never late.
- `written_at`, just after `send_frame` returns. `send_gap()` is
  normally microseconds; more says the task was held up on its way to
  the write.
- `received_at`, just after the `recv_frame` of the answering frame,
  not of a frame skipped before it, or the last read of a reply of
  another shape. The reply reached the host earlier by however long the
  host took to notice it. For a command with no reply it is
  `written_at`, and for a silence that answers, the instant the
  exchange stopped listening.

The device handled the command within `[sent_at, received_at]`
(`round_trip()`), provided the answer is this command's reply; a
protocol with untagged replies can be handed one left from an earlier
exchange, and then `round_trip()` is shorter than the link allows.
Where in the interval the device acts is the protocol's, and a driver
dating a value the device latched picks the instant. Host load lands on
the reply's side, so a device that latches on receipt is dated better
by `sent_at`. The request-and-reply serial drivers date by
`received_at`; the GTi dates a position by `sent_at`, because with
ConformU running on the same Raspberry Pi, replies on its poll task
were measured noticed 40–61 ms late, median 42 ms
([star-adventurer-gti.md](../services/star-adventurer-gti.md#encoder-samples-and-the-read-instant)).
The crate's timing tests use a 41 ms reply delay for that reason.

## Module layout

| File | Holds |
|------|-------|
| `src/lib.rs` | Re-exports; `BoxFuture`, so the crate needs no `futures` |
| `src/shared.rs` | `SharedTransport`: both lifecycles, the safety debt, the supervisor and the attempt; `DEFAULT_RECONNECT_INTERVAL`, `MIN_RECONNECT_INTERVAL` |
| `src/session.rs` | `Session`, `WhileOpen`, `Hooks` with `on_cold_start`, `StateAssertion`, the connection cell |
| `src/connection.rs` | `Connection`: the command lock, the exchange and its settle, the wire-failure count and signal, wire tracing; `WireTiming` |
| `src/codec.rs` | `Codec`, with `reply` and `decode_reply` |
| `src/reply.rs` | `ReplySpec`, `ReplyShape`, `Silence`, `Reply` |
| `src/transport.rs` | `FrameTransport` with `recv_reply` and its default, `TransportFactory`, `SerialFrameTransport` with its reading of each shape and the reply filler, `UdpFrameTransport`, `open_serial_port`, `open_tcp_stream`, `DEFAULT_IO_TIMEOUT` |
| `src/read_stamp.rs` | `ReadStamp`, `Stamped` |
| `src/error.rs` | `TransportError`, `SessionError` |

## Testing

Unit tests sit with what they pin: in `shared.rs` the request gate,
and `is_serving()` agreeing with it, against flags set by hand to a state
no caller can schedule, the publish gate, a withheld recovery waking
nobody and leaving a wait for the transport to serve unended, the outage counts, `Notify`'s
permit semantics, and `notify_waiters` waking a `Notified` that has not
yet been polled; in
`connection.rs` the exchange outliving its caller, the instants, the
discard, by default before every command, the undecodable skip, a frame
a failed exchange left on a `tokio::io::duplex` stream dropped before
the next request goes out (and answering it under a codec that keeps
its input), that `Silent`, `Late` and `Nothing`
count no wire failure and raise no signal, that the skip budget runs
over replies read and never over silence, that a settle outlives its
caller, and the instants of a reply that did not come; in
`transport.rs` framing, the absent flush, timeouts and the retry
ladder, each reply shape over a `tokio::io::duplex` stream, the filler
dropped where a reply begins and kept inside one, `Silent` and `Late`
at their bounds on a paused clock, a line that will not settle failing
with `Framing`, `Eof` within a silence bound, `recv_reply`'s default
over a unit transport, and the connect bound through a split-out helper
on a paused clock, as the retry ladder is.

| File in `tests/` | Pins |
|------|------|
| `race.rs` | Concurrent first acquires open and handshake once; a session queued behind another's exchange is timed from its own |
| `rollback.rs` | A failed 0→1 — the factory, the handshake, a panic in the handshake, a panicking poll constructor — leaves the refcount at zero, and the next acquire opens again |
| `idempotent.rs` | Sequential acquires share one open; a reacquire handshakes again; the `Drop` release; availability by phase |
| `while_open.rs` | The poll task's lifetime in `LazyAcquire`; the abort of one that ignores cancellation |
| `lifecycle.rs` | `start` and `shutdown`, `start_at_connect` (a start after a failed one, a refusal while reconnecting, two connects racing, the retirement a shutdown leaves in either order), the startup gate's two failures, promotion, the `ServiceLifetime` release, releasing the port with sessions alive, panicking hooks, the quiesce before a cold open, tolerated probes; the cold-start hook after the no-client assertion and before the publish, its two failures, the debt it leaves alone, and the paths that never run it: promotion, `acquire`, the lazy 0→1, a reconnect, a release and `shutdown()` |
| `reconnect.rs` | The supervisor and `reconnect_now`: the cell swap, `Reconnecting`, recovery by signal and by tick, close-before-open, the no-client replay, the debt across reconnects and lazy opens, refused stops, the cadence floor, panics mid-attempt |
| `serving.rs` | `is_serving()` from a start through a failed and a successful reconnect to `shutdown()`; a wait for the transport to serve that ends at once, at a cold start, at a lazy open and at the supervisor's recovery, each after a window where it must not end |
| `tcp.rs` | `open_tcp_stream` and the stream transport against a local listener: `TCP_NODELAY` on what it returns, a refused connect as `Open`, a reset and an EOF waking the supervisor, a fresh connection after each, and a silence-bounded exchange and the filler on a live socket, under a codec that keeps its input so that the line feed after a reply reaches the next exchange |

`tests/common/mod.rs` holds an echo codec and transport, a counting
`ProgrammableFactory`, and an `ExclusiveFactory` that refuses to open
while a transport it handed out is alive, as a Windows COM port does: a
test of close-before-open passes on the programmable one whether the
order is right or wrong. A driver's own tests use `transport-doubles`:
`HoldingFactory` for store-order races ([testing.md](../skills/testing.md)
§6.14), `FailingFactory` to fail the next frame sent.

A driver whose device declares reply shapes, as `ap-mount`'s does, gets
the crate's reading of them under test by putting its simulator at the
far end of a `tokio::io::duplex` stream wrapped in
`SerialFrameTransport`, rather than behind a `FrameTransport` of its
own: the simulator then writes bytes, and a line feed after a reply, a
silence and a reply that comes late reach the driver through the same
code they reach it through on the wire.

## Dependencies

`async-trait`, `derive_more`, `thiserror`, `tokio`, `tokio-serial`,
`tokio-util` (the cancellation tokens) and `tracing`. The `test-util`
feature compiles `reconnect_now` and what only it uses. TCP adds none:
`tokio`'s `net`, which the UDP transport already uses, covers the
resolution, the connection and `TCP_NODELAY`.
