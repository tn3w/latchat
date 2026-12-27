# Contributing to latchat

This page is for people who want to change latchat or check how it works. The
[README](../README.md) explains what it does for its users and where its limits are.

| You want to | Go to |
|---|---|
| Report a bug or share an idea | [Issues](https://github.com/tn3w/latchat/issues) |
| Report a security problem | [SECURITY.md](SECURITY.md) |
| Understand the protocol | [Architecture](#architecture) |
| Change the code | [Build](#build), then [Rules for changes](#rules-for-changes) |

- [Architecture](#architecture)
- [How a message travels](#how-a-message-travels)
- [How a call travels](#how-a-call-travels)
- [What the server sees](#what-the-server-sees)
- [Design decisions](#design-decisions)
- [Known weaknesses](#known-weaknesses)
- [Where to find things](#where-to-find-things)
- [Build](#build)
- [Test and check](#test-and-check)
- [Release](#release)
- [Rules for changes](#rules-for-changes)
- [Review](#review)
- [Who decides](#who-decides)

## Architecture

Every client uses the same Rust package, `core`. It holds everything that matters for
security: Signal sessions, Tor, bridges, contacts, groups, devices, calls and the
database. A client only draws the screens, records and plays media, and keeps the key of
the database.

```mermaid
flowchart TD
    android["android<br>Kotlin and Compose"] -- UniFFI --> core["core<br>the package latchat"]
    terminal["core/examples/chat.rs<br>terminal client"] --> core
    core -- starts as a program --> lyrebird["core/lyrebird<br>WebTunnel client"]
    core -- hosts mailboxes on a phone --> server["server<br>blind mailbox"]
    core --> wire["server/wire<br>frames, TLS, puzzles"]
    server --> wire
```

| Directory | Content |
|---|---|
| [`core`](../core) | The package `latchat`. Signal through libsignal, Tor through Arti, storage in SQLCipher |
| [`server`](../server) | A mailbox for sealed blobs, in memory only. A program, and a library inside every client |
| [`server/wire`](../server/wire) | What client and server share: frames, post-quantum TLS and Equi-X puzzles |
| [`android`](../android) | The Android app. Gradle also builds the Rust package, its Kotlin bindings and Lyrebird |
| [`android/fdroid`](../android/fdroid) | Texts and configuration of our own F-Droid repository, which every [release](#release) signs |
| [`core/lyrebird`](../core/lyrebird) | A Go module that only pins the version of the Tor Project's Lyrebird |

## How a message travels

```mermaid
sequenceDiagram
    participant A as App of Alice
    participant S as Mailbox server
    participant B as App of Bob
    Note over A,B: Every connection runs through a WebTunnel bridge and Tor to an onion service
    A->>A: Pad, split, encrypt with Signal, seal
    A->>S: Put: address, puzzle solution, sealed blob
    S-->>A: Stored
    loop At random intervals, also without messages
        B->>S: Take: read keys of Bob mixed with decoys
        S-->>B: Oldest blob, or Empty
    end
    B->>B: Open the seal, decrypt, put parts together
    B->>S: Next Take acknowledges the blob
    S->>S: Delete the blob
    B->>S: Put: receipt, sealed like any other message
    A->>S: Take
    S-->>A: Receipt, the message is delivered
```

A message is wrapped from the inside out:

1. **Content** is a text, file, poll, reply, reaction, edit, deletion, receipt, group
   update or call offer. Its length is padded with Padmé, so only a rough size remains
   visible in the number of parts.
2. **Fragments** of 3,600 bytes, or 1,900 while the session still carries its handshake.
3. **Signal** encrypts each fragment with PQXDH and the Triple Ratchet.
4. **The seal** is XChaCha20-Poly1305 with a key that only the two devices know. It hides
   the headers of Signal from the server. Every sealed blob has 3,866 bytes.
5. **The frame** has 3,962 bytes, for every request and every answer. With the overhead of
   TLS it fills exactly 8 Tor cells.
6. **TLS 1.3** with X25519MLKEM768 as the only key exchange, inside the Tor circuit.

Alice keeps the sealed blob until the receipt of Bob arrives. If the server restarted, its
random instance number changed, and she sends the blob again. She also does so after 7
days, when the server has deleted it, and gives up after 30 days.

An invite holds a random secret, the identity key of the inviter and the server, if it is
not the default one. Both sides derive their mailbox addresses and seal keys from the
secret with HKDF. The first answer replaces it, so an old invite is worthless. It is
renewed about every 30 days after that.

## How a call travels

```mermaid
sequenceDiagram
    participant A as App of Alice, the caller
    participant S as Mailbox server
    participant B as App of Bob
    A->>A: Open a temporary onion service
    A->>S: Sealed offer: onion address, certificate, token
    S-->>B: Sealed offer
    B->>B: Ring
    B->>A: Connect to the onion service through Tor
    B->>A: TLS with the certificate from the offer, then the token
    A->>S: Sealed message: answered, other devices of Bob stop ringing
    loop Until somebody hangs up
        A->>B: Packets of one size at a constant pace
        B->>A: Packets of one size at a constant pace
    end
```

- The caller hosts, so the server never carries a call. It only delivers the sealed offer.
- The app prepares the onion service while it is open, so a call can ring sooner.
- If Bob has verified Alice and does not hide the delivery of messages, his app connects
  while it still rings. Otherwise it waits for the answer, because connecting reveals that
  Bob is online.
- A voice packet fills one Tor cell every 60 ms, a video packet four cells every 40 ms,
  also in silence. If too many packets are underway, the line waits instead of adding
  delay.
- After a declined call, the same caller stays silent for a minute, after a missed one for
  15 seconds.

## What the server sees

| It sees | It does not see |
|---|---|
| Random mailbox addresses, which are hashes of the read keys | Names, contacts, groups or invites |
| Sealed blobs of one size and when they arrive | Content, type, sender or the headers of Signal |
| Which read keys one circuit asks for, mixed with decoys | How many contacts there are |
| When a client is connected | Its IP address or its bridge |

The address of a mailbox is the SHA-256 hash of its read key. Whoever may write to it
knows only the address, and can neither read nor delete.

The server can still group mailboxes: one client asks for its keys over the same two
circuits, and after several interruptions it can link the mailboxes that this client
writes to. It has no accounts, logs or database, and forgets blobs after delivery, after 7
days or when it restarts.

## Design decisions

### Against traffic analysis

| Decision | Why |
|---|---|
| Independent random clocks for sending and receiving, with cover frames when there is nothing to send | An idle client looks like one that chats, and a file does not speed anything up |
| Files leave more slowly than contacts read, at random intervals that ignore receipts. Texts take the next turn of the file, cover fills the rest | Texts would otherwise wait behind a file on the server. A pause until receipts arrive would show which mailboxes belong together |
| Separate Tor circuit for each contact that is written to | The server cannot tell at once that these mailboxes have the same writer |
| Cover follows the last circuit in 9 of 10 cases | Real messages follow each other on one circuit too |
| At most one new circuit per beat, and a random pause before reconnecting | Circuits that appear together belong to the same user |
| Leaving the app or starting and ending a call changes the pace only after a random delay | The network would otherwise see the exact moment |
| Servers that only strangers from groups use are asked at growing intervals | They could otherwise refuse messages, or claim a restart, to see when the phone is online |
| Receipts wait for hours, and at random, if the sender is no contact or the user hides the delivery | A receipt would otherwise tell everybody in a group when the phone is online |
| Repeated messages are not confirmed at once | A server could repeat old blobs to see which mailbox the answer goes to |
| At most 5 frames underway on shared servers | Some bridges carry only 15 KB/s, more would queue for seconds |
| Vanguards in full mode | Attackers could otherwise find the bridge of a phone that hosts a service |

### Cryptography

| Decision | Why |
|---|---|
| libsignal instead of an own implementation | It is reviewed and widely used. latchat only stores its keys and sessions |
| Sessions without post-quantum protection are refused in both directions | No contact can downgrade a session |
| Parts of files are encrypted when they leave, and wait in the encrypted database until then | Signal keeps the keys of the last five turns only, and texts overtake files |
| One key exchange in TLS, no tickets and no resumption | Nobody can negotiate the protection away or link two connections |
| Servers are authenticated by their onion address, calls by the certificate in the offer | There is no authority to trust |
| One safety number for a whole group, a SHA-512 hash over all keys, their names and which of them belong to one person | The admin tells every member who the others are, so all have to see the same list |
| Members tell each other this number about once a day | An admin who shows different lists is noticed without anybody comparing |
| Replies, reactions and votes contain a hash of their message | Its author could show everybody another message under the same identifier. An edit changes the hash, so earlier answers no longer appear below the new text |
| Invites are plain text without a scheme | Another app could register for the scheme and catch them |
| Only the first device adds and removes others, and contacts are told | A stolen second device cannot take over the account |

### On the server

| Decision | Why |
|---|---|
| On `SIGHUP` the server becomes the new program and hands itself the messages in a file that exists only in memory | An update loses nothing and writes nothing to the disk |
| The process and its open port stay the same | Connections wait for a moment instead of being refused |

### Against spam

Every blob on a shared server needs the solution of an Equi-X puzzle. It takes a phone a
moment and gains little from graphics cards or special chips. The puzzle depends on the
TLS connection, so nobody can prepare or reuse solutions. The price doubles with every
eighth of the server that is full. The app solves puzzles in advance, one at a time, and
stops at a maximum, so a hostile server cannot drain the battery.

Servers on phones and calls ask for no puzzles, because only contacts know their
addresses. They accept about one visit per second, with short bursts, and turn away
everybody without a mailbox there.

### On the phone

| Decision | Why |
|---|---|
| The key of the database is encrypted with a key in the Android keystore. A password goes through Argon2id first | Every guess needs the phone |
| Received pictures are decoded in Rust, videos and sound only by software decoders, and all of them only after a tap. Calls use another decoder on phones without a software one | Media parsers are the usual target of attacks without a click |
| The type of a file is recognised by its first bytes | A sender could otherwise pick the parser |
| Memory tagging, GWP-ASan and zeroed memory are on, where the phone supports them | Memory bugs become crashes instead of exploits |
| Screens are marked as sensitive from Android 14 on | Accessibility services that are not declared as tools for people with disabilities cannot read them |
| The keys of Tor stay in memory or in the encrypted database | Tor would write them to plain files |
| Tor can write its bridge neither to its state nor to its cache | These files are not encrypted. Tor therefore measures again at every start how fast circuits are. Its other files only show that it is used, as the installed app does |
| Reactions are limited to a fixed list of emoji | Any other text could pretend to be a message |

### Bridges

WebTunnel is the only transport, because it looks like an ordinary HTTPS connection to a
website. The app gets its bridges from Moat, the service of the Tor Project, through
domain fronting. The captcha of Moat currently always shows the same word, so the app
answers it by itself and asks the user if that stops working.

## Known weaknesses

The README lists the [limits](../README.md#limits) that users should know. These are more
technical:

- Writing to a contact who hosts a hidden service sends extra frames. The regular visits
  there while an invite is open do so too.
- Filling the shared server for a week costs an attacker about 60 processor hours. Nothing
  is lost then, but new messages wait until there is room.
- The identity keys of Signal are classical, as in Signal itself. So are the circuits of
  Tor, but they carry only post-quantum encrypted content.
- A second device can introduce devices of contacts, and these are not signed. Whoever
  stole one could add a device of their own to a chat, which stays there after the stolen
  one is removed. The app shows that a device was added, and the chat is no longer verified.

## Where to find things

| Start here | For |
|---|---|
| [`core/src/lib.rs`](../core/src/lib.rs) | Everything a client can call, and what it is told |
| [`core/src/relay.rs`](../core/src/relay.rs) | Clocks, circuits, cover traffic, puzzles, hosting |
| [`core/src/tor.rs`](../core/src/tor.rs) | Arti, bridges and onion services |
| [`core/src/signal.rs`](../core/src/signal.rs) | Sessions, keys and safety numbers with libsignal |
| [`core/src/secret.rs`](../core/src/secret.rs) | Mailbox addresses, seals and decoys |
| [`core/src/outbox.rs`](../core/src/outbox.rs), [`inbox.rs`](../core/src/inbox.rs) | Sending and receiving, padding, fragments, limits |
| [`core/src/content.rs`](../core/src/content.rs) | Every kind of message |
| [`core/src/groups.rs`](../core/src/groups.rs), [`devices.rs`](../core/src/devices.rs) | Members, introductions, linked devices |
| [`core/src/responses.rs`](../core/src/responses.rs) | Reactions and votes |
| [`core/src/deletions.rs`](../core/src/deletions.rs) | Deleting single messages |
| [`core/src/call.rs`](../core/src/call.rs) | Offers, the onion service of a call and its packets |
| [`core/src/moat.rs`](../core/src/moat.rs) | How the app gets bridges |
| [`core/src/schema.sql`](../core/src/schema.sql) | The database |
| [`server/src/store.rs`](../server/src/store.rs) | Storing, delivering and forgetting blobs, the price |
| [`server/wire/src/lib.rs`](../server/wire/src/lib.rs) | Requests, answers and their sizes |
| [`Vault.kt`](../android/app/src/main/kotlin/dev/tn3w/latchat/Vault.kt) | The key of the database and the app lock |
| [`ConnectionService.kt`](../android/app/src/main/kotlin/dev/tn3w/latchat/ConnectionService.kt) | The connection in the background |
| [`CallMedia.kt`](../android/app/src/main/kotlin/dev/tn3w/latchat/CallMedia.kt), [`Attachments.kt`](../android/app/src/main/kotlin/dev/tn3w/latchat/Attachments.kt) | Sound and video of calls, encoding of attachments |

## Build

| For | You need |
|---|---|
| Rust packages | Rust, CMake, Clang and protoc |
| Lyrebird | Go |
| Android app | All of the above, a JDK, the Android SDK, the NDK version from [`build.gradle.kts`](../android/app/build.gradle.kts), `cargo-ndk` and both Rust targets |

The terminal client is the fastest way to try a change over the real Tor network:

```sh
cd core/lyrebird
CGO_ENABLED=0 go build -o ../../target/lyrebird \
  gitlab.torproject.org/tpo/anti-censorship/pluggable-transports/lyrebird/cmd/lyrebird
cd ../..
cargo run --release -p latchat --example chat -- data Alice target/lyrebird
```

It is an example with a fixed database key, not a client for real messages.

For the Android app:

```sh
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk
cd android && ./gradlew assembleDebug
```

`assembleRelease` signs the app if `KEYSTORE_FILE`, `KEYSTORE_PASSWORD`, `KEY_ALIAS` and
`KEY_PASSWORD` are set.

## Test and check

These run for every push and pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cd android
ktlint "app/src/**/*.kt"
./gradlew assembleDebug lintDebug
```

Warnings of the compilers, Clippy and ktlint 1.8.0 fail the build. The checks also fuzz
the server for a minute with [`server/fuzz`](../server/fuzz/fuzz_targets/server.rs).
CodeQL and Semgrep scan the code and the workflows, OpenSSF Scorecard rates the
repository, and pull requests must not add packages with known vulnerabilities.

The tests in [`core/src/tests.rs`](../core/src/tests.rs) start whole phones and a server in
one process. They replace Tor with local connections and use a much faster pace, so they
need no network. What depends on real bridges, such as calls and timeouts, has to be tried
by hand.

## Release

1. In one pull request, raise `versionCode` and `versionName` in
   [`build.gradle.kts`](../android/app/build.gradle.kts) and `version` in
   [`Cargo.toml`](../Cargo.toml), and describe the version in the
   [changelog](CHANGELOG.md) and in
   [`changelogs/<versionCode>.txt`](../android/fdroid/metadata/dev.tn3w.latchat/en-US/changelogs),
   with at most 500 characters.
2. Try the build with `gh workflow run release.yml`. A release tag can never be moved.
3. Tag the commit on `main`, for example `git tag -s v0.1.0 -m v0.1.0`, push the tag and
   approve the signing on GitHub.

[`release.yml`](workflows/release.yml) then publishes the APK and `fdroid-repo.tar.gz`,
the signed F-Droid repository from [`android/fdroid`](../android/fdroid), which
www.tn3w.dev serves within minutes.

## Rules for changes

**Security**

- Do not write cryptography. Use libsignal, rustls and the RustCrypto packages, and
  explain every new use of them.
- WebTunnel stays the only transport. No Snowflake, Meek or obfs4 for Tor.
- Do not weaken the clocks, the cover traffic, the sizes or the limits in `relay.rs` and
  `wire` to make something faster. If a change touches them, say what an observer can
  learn from it.
- Everything from a contact or a server is hostile: check sizes and counts before storing
  it.
- The README promises only what the code does. Change both together.

**Code**

- Simple code that is easy to read, with early returns and names without abbreviations.
- Comments only say why, never what or how.
- At most 90 characters per line.
- Every source file starts with the copyright and license lines of the others.
- Every bug fix and every new feature comes with automated tests. Say so in the pull
  request if one is only possible by hand, such as for real bridges.
- Until 1.0, change the database and the frames directly, without migrations or code for
  older versions. Say in the changelog if an update breaks something.

## Review

Fork, branch off `main`, and open a pull request with one topic. Say what changed and how
you tested it. A change is accepted when:

- it fits latchat and is no larger than needed
- it handles errors, bad connections and hostile input
- new dependencies, permissions, connections and changes to workflows have a reason
- its tests fail without the change and pass with it
- a visible change for users is in the [changelog](CHANGELOG.md)
- all checks pass

## Who decides

[tn3w](https://github.com/tn3w) maintains latchat alone: reviews and merges changes, makes
the releases and answers security reports. Decisions are made in the open, in issues and
pull requests, and anyone can argue for a different one there. Everyone follows the
[Code of Conduct](CODE_OF_CONDUCT.md).

By contributing you agree that your work is published under the [AGPL-3.0](../LICENSE).
