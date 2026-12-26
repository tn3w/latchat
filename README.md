# latchat

A messenger without accounts, phone numbers or a contact directory. Every connection runs
through a WebTunnel bridge and Tor to an onion service. Messages are encrypted with the
Signal protocol.

```
app ─ Signal ─ WebTunnel bridge ─ Tor ─ onion service ─ Tor ─ WebTunnel bridge ─ app
```

| Directory | Content |
| --- | --- |
| [core](core) | The package that every client uses: Signal, Tor, bridges, chats, groups, calls |
| [server](server) | A blind mailbox that keeps sealed blobs in memory, also built into every client |
| [wire](wire) | The frames that the package and the server exchange |
| [android](android) | The Android app, in Kotlin and Compose |
| [lyrebird](lyrebird) | Pins the WebTunnel client of the Tor Project |

## What it protects

| Who watches | What they see |
| --- | --- |
| Phone network, ISP, state | HTTPS to the website of a WebTunnel bridge, in frames of one size at random intervals that do not depend on your messages |
| Bridge | Your IP address and that you use Tor, not what for |
| Server | Random mailbox addresses and sealed blobs of 4 KiB. It can tell which mailboxes one client reads, and when that client is online. After several interruptions it can also link the mailboxes that the client writes to |
| Contact | Your name, your messages and roughly when you are online, not your IP address |

- **Contacts** meet through invites that work once and name the key of the inviter. Nothing
  is registered anywhere. Compare the safety number to rule out that somebody replaced an
  invite on its way or opened it first.
- **Messages** use libsignal with PQXDH and the Triple Ratchet. Sessions without post-quantum
  protection are refused. A second layer hides the Signal headers from the server, and TLS
  with ML-KEM protects the way to it.
- **Traffic** follows random clocks. An idle client sends the same frames as a chatting one,
  and a file does not speed them up. Every contact is written to over a separate Tor circuit.
- **Devices** have their own Signal identity each. An empty app joins yours with a one-time
  code, after you compared a number on both. Only your first device can add and remove
  others. Contacts are told about every new device and lose the verified mark.
- **Calls** run over a temporary onion service on the phone of the caller, never over the
  server. Packets have one size and leave at a constant pace, also in silence.
- **The server** has no accounts, logs or database. It forgets blobs after delivery, after
  7 days, or when it restarts. Senders then send again.
- **Spam** costs work: every stored blob needs the solution of an Equi-X puzzle, which takes
  a phone a moment and gains little from graphics cards or special chips. The price doubles
  with every eighth of the server that is full. The app solves puzzles in advance.
  Calls and servers on phones ask for no puzzles, as only contacts know their addresses.
  They accept few visits per second and turn away everybody without a mailbox there.
- **The phone** keeps everything in an SQLCipher database. Its key is in the Android keystore
  and can be locked with a password (Argon2id), a fingerprint or the screen lock.
- **Pictures and videos** are always encoded again before sending, which shrinks them and
  removes the location and other metadata. Audio is encoded again above 1 MB. Other files
  are sent unchanged and can have up to 1 MB. Received media is only opened when you tap
  it. Pictures are decoded by memory-safe code, videos and sound only by software decoders.

## Settings

| Setting | Effect |
| --- | --- |
| Disappearing messages | Both sides delete messages after the chosen time, per chat or for all new chats |
| Read receipts, delivery | Decide what your contacts see |
| Lockdown | No receipts, previews or message texts in notifications, no calls or groups from unverified contacts. With an app lock, the app also closes completely when it locks |
| App lock | The database key is only released after you unlock |
| Servers | Add your own servers, or use none at all |

## Without a shared server

Every client can host hidden services and share them with its contacts, who then write to it
directly. Add one under Settings → Servers and remove the shared server. Your contacts move
along on their own. Two clients that both do this need no server, but both have to be online
at the same time to exchange messages. Such a client sends no cover traffic, so an observer
can see when it exchanges messages.

## Limits

- Nobody has audited this code.
- Post-quantum means hybrid: ML-KEM together with X25519, so both must break. The identity
  keys of Signal are classical. Tor circuits are classical too, but carry only
  post-quantum encrypted content.
- A new device starts without the old messages. A group is managed on the device that
  created it. Its admin introduces the members to each other and could replace their keys;
  compare safety numbers with members who matter.
- Hiding the delivery state only hides it: the app still confirms messages, because the
  sender would otherwise repeat them.
- Free WebTunnel bridges are often slow. Calls then lose some sound, and connecting can take
  half a minute.
- Somebody who watches both ends for long can still notice when a client is online, transfers
  a large file or is in a call. The pace also shows the network and the server when the
  app is open.
- Members of a group see each other's delivery receipts and can thereby test who is
  online, also after one of them deleted the other as a contact.
- Writing to a contact who hosts a hidden service sends extra frames. The regular visits
  there while an invite is open do so too.
- Filling the shared server for a week costs an attacker about 60 processor hours. Nothing
  is lost then, but new messages wait until there is room.
- Whoever knows the address of a hidden service on a phone can keep others from reaching
  it. Contacts you delete still know it; host a new one and remove the old one.
- Members of a group choose their own names. Compare the safety number in the member list.
- Cover traffic costs about 70 MB per hour each way with the app open and 100 MB per day
  in the background.
- Files are slow, because a faster pace would reveal them: 300 KB take about 40 seconds and
  1 MB about 2.5 minutes.
- Another app on the phone can register for `latchat:` links. Scan or paste invites if you do
  not trust your other apps.
- The state of Tor, such as its bridges and guards, is stored unencrypted beside the
  database.
- Bridges come from the Tor Project through domain fronting. Its captcha currently always
  shows the same word, so the app answers it. It asks you if that stops working.

## Build

The desktop example needs Rust, Go, CMake, Clang and protoc:

```sh
cd lyrebird
CGO_ENABLED=0 go build -o ../target/lyrebird \
  gitlab.torproject.org/tpo/anti-censorship/pluggable-transports/lyrebird/cmd/lyrebird
cd ..
cargo run --release -p latchat --example chat -- data Alice target/lyrebird
```

The Android app also needs the Android SDK, its NDK, both Rust targets and `cargo-ndk`:

```sh
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk
cd android && ./gradlew assembleDebug
```

To run your own server, start `cargo run --release -p latchat-server`, point a Tor onion
service with port 80 at it and add its address under Settings → Servers. These lines in
the `torrc` keep strangers from exhausting its connections:

```
HiddenServiceMaxStreams 4
HiddenServiceMaxStreamsCloseCircuit 1
HiddenServiceEnableIntroDoSDefense 1
HiddenServicePoWDefensesEnabled 1
```

Also allow the server and Tor many open files, for example 20,000.

## License

[AGPL-3.0](LICENSE), as libsignal requires.
