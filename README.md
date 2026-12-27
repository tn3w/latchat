<h1 align="center">
<img src=".github/assets/latchat-icon.svg" width="56" align="absmiddle" alt=""> latchat
</h1>

<p align="center">
<b>Private chats and calls over Tor, without an account.</b><br>
No phone number · no email address · no contact directory
</p>

<p align="center">
<a href="https://github.com/tn3w/latchat/releases/latest"><img src="https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Ftn3w%2Flatchat%2Fmain%2FCargo.toml&query=%24.workspace.package.version&prefix=v&style=flat-square&labelColor=061b28&label=version&color=0b6b62" alt="Latest version"></a>
<img src="https://img.shields.io/badge/Android-10%2B%20(API%2029)-0f4c57?style=flat-square&labelColor=061b28" alt="Android 10 or newer, API 29">
<img src="https://img.shields.io/badge/encryption-Signal%20protocol-0b6b62?style=flat-square&labelColor=061b28" alt="Encrypted with the Signal protocol">
<a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-0f4c57?style=flat-square&labelColor=061b28" alt="AGPL-3.0 license"></a>
<a href="https://github.com/tn3w/latchat/actions/workflows/check.yml"><img src="https://img.shields.io/github/actions/workflow/status/tn3w/latchat/check.yml?style=flat-square&labelColor=061b28&branch=main&label=CI&color=0f4c57" alt="CI status"></a>
<a href="https://www.bestpractices.dev/projects/18744"><img src="https://img.shields.io/cii/level/18744?style=flat-square&labelColor=061b28&label=best%20practices&color=0f4c57" alt="OpenSSF Best Practices"></a>
</p>

<p align="center">
<a href="https://github.com/tn3w/latchat/releases/latest/download/latchat.apk"><img src="https://dl.shlf.bid/badges/v2/get-it-on-github.png" height="60" alt="Get it on GitHub"></a>
<a href="https://apps.obtainium.imranr.dev/redirect?r=obtainium://app/%257B%2522id%2522%253A%2522dev.tn3w.latchat%2522%252C%2522url%2522%253A%2522https%253A%252F%252Fgithub.com%252Ftn3w%252Flatchat%2522%252C%2522author%2522%253A%2522tn3w%2522%252C%2522name%2522%253A%2522latchat%2522%252C%2522additionalSettings%2522%253A%2522%257B%255C%2522apkFilterRegEx%255C%2522%253A%255C%2522%255Elatchat%255C%255C%255C%255C.apk%2524%255C%2522%257D%2522%257D"><img src="https://dl.shlf.bid/badges/v2/badge_obtainium.png" height="60" alt="Get it on Obtainium"></a>
<a href="https://fdroid.link/#https://www.tn3w.dev/fdroid/repo?fingerprint=B1CE6C90DFB89492C43564B469C305B2722B59E1D991F2C9FBF7E46A54A642F4"><img src="https://dl.shlf.bid/badges/v2/get-it-on.png" height="60" alt="Get it on F-Droid"></a>
</p>

<p align="center">
<picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/screenshots/dark/1_chats.webp"><img src=".github/assets/screenshots/light/1_chats.webp" width="24%" alt="List of chats, connected through Tor"></picture>
<picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/screenshots/dark/2_chat.webp"><img src=".github/assets/screenshots/light/2_chat.webp" width="24%" alt="Chat with a picture and a voice message"></picture>
<picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/screenshots/dark/3_call.webp"><img src=".github/assets/screenshots/light/3_call.webp" width="24%" alt="Voice call"></picture>
<picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/screenshots/dark/4_settings.webp"><img src=".github/assets/screenshots/light/4_settings.webp" width="24%" alt="Settings for chats and security"></picture>
</p>

> [!WARNING]
> latchat is new and nobody independent has audited it. Please read [the limits](#limits)
> before you rely on it.

## Why latchat?

- 🪪 **No account**: pick a name and invite somebody with a QR code or a short text
- 💬 **Chats and groups**: text, voice messages, pictures, videos and files up to 1 MB,
  with replies, emoji reactions and polls. Forward messages, correct what you wrote, or
  delete it again
- 🔕 **Mute or pin** single chats and groups, without anybody learning about it
- 🔎 **Search** through all messages, only on your phone
- 📞 **Calls**: voice and video, directly from phone to phone through Tor
- 🌐 **Made for watched networks**: your provider sees an ordinary HTTPS connection to a
  website
- ⏳ **Disappearing messages**: from 30 seconds to 4 weeks, per chat or for all new ones
- 📱 **Several devices**: link another phone, each one has its own keys
- 🏠 **Your own server, or none**: run one yourself, or let your phones talk directly

## How it protects you

```mermaid
flowchart LR
    you["Your phone"] --> bridge["WebTunnel bridge<br>looks like a website"] --> tor["Tor"]
    tor --> server["Server<br>sealed messages only"]
    contact["Your contact"] --> other["Another bridge"] --> tor
```

| Who watches | What they see |
|---|---|
| **Phone network, provider, state** | HTTPS to the website of a WebTunnel bridge, at a random pace that does not depend on your messages |
| **Bridge** | Your IP address and that you use Tor, not what for |
| **Server** | Random mailbox addresses and sealed messages of one size. It can tell which mailboxes one app reads and when that app is online. After several interruptions it can also link the mailboxes the app writes to |
| **Contact** | Your name, your messages and roughly when you are online, not your IP address |

- **Messages** are encrypted with the Signal protocol, including its post-quantum
  protection. Sessions without that protection are refused.
- **Invites** work once. Compare the safety number to rule out that somebody replaced an
  invite on its way or opened it first.
- **Groups** have one safety number that covers all members and their keys. The apps also
  compare their lists of members, and warn about a member whose name looks like the one of
  a contact but who has a different key.
- **Traffic** looks the same whether you write or not. The app sends cover traffic for
  that.
- **Calls** run over a temporary onion service on the phone of the caller. The server only
  delivers the sealed call offer.
- **Your phone** keeps everything in an encrypted database. Lock it with a password, your
  fingerprint or the screen lock.
- **Pictures and videos** are encoded again before sending, which removes the location and
  other metadata. Other files are sent as they are, only audio above 1 MB is encoded
  again.
- **Received media** is only opened when you tap it.
- **Lockdown mode** turns off media previews, receipts and message texts in notifications,
  and ignores calls and groups from unverified contacts. With an app lock, the app also
  closes completely when it locks.
- **Screenshots** are blocked and the keyboard is asked not to learn, unless you allow it.

[CONTRIBUTING.md](.github/CONTRIBUTING.md) explains how all of this works.

## Limits

- **No audit**: nobody independent has reviewed this code.
- **Early version**: until 1.0, an update may require you to start again without your old
  chats and contacts. The changelog says so.
- **Watching both ends**: somebody who observes both sides for long can still notice when
  an app is online, transfers a large file or is in a call. The pace also shows the
  network and the server when the app is open.
- **Speed**: free WebTunnel bridges are often slow. Connecting can take half a minute,
  calls lose some sound and video can be choppy. 300 KB take about 2.5 minutes and 1
  MB about 8, because a faster pace would reveal files and hold up texts.
- **Data**: cover traffic costs about 70 MB per hour each way with the app open, and 100
  MB per day in the background.
- **Groups**: the admin introduces members to each other and could replace the keys of
  members you do not know otherwise. Compare the safety number of the group, best with
  everybody, and look at how many devices each member has. A warning about different
  lists takes at least two days and needs another member who is a contact of yours.
- **Receipts**: your app still confirms messages if you hide the delivery, and to members
  of a group who are not your contacts, because their apps would otherwise repeat them. It
  does so hours later at a random time, which shows only that you were online then. Many
  members who work together learn it more often, up to every half hour.
- **Servers of others**: whoever runs a server sees when your app delivers something there.
  If only strangers from a group use it, your app asks at growing intervals of up to 85
  minutes, so your messages can also reach them that much later. Hidden delivery does not
  slow this down for your contacts.
- **Links**: your browser opens them without the Tor connection of latchat, so the website
  sees your IP address. The app warns you first; copy the link into Tor Browser instead.
- **New members and devices**: your app answers them at once, even if you hide the delivery
  or have deleted the contact who leads the group. This shows that you are online, but you
  always see a notice about it in the chat.

## Get latchat

Pick one of the buttons above:

- **F-Droid**: add [our own repository](#our-own-f-droid-repository) and get updates.
- **Obtainium**: get updates straight from GitHub.
- **GitHub**: download `latchat.apk`, [verify it](.github/SECURITY.md#verify-a-release) and
  update it yourself.

All of them have the same app, signed with the same key, so you can switch and keep your
chats.

### Build it yourself

You need Rust, Go, CMake, Clang, protoc, a JDK and the Android SDK with its NDK. Then
connect a phone and run:

```sh
git clone https://github.com/tn3w/latchat.git && cd latchat
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk
cd android && ./gradlew installDebug
```

It runs on 64-bit phones with Android 10 or newer. On other systems there is only a
[client for the terminal](.github/CONTRIBUTING.md#build) to try things out.

## Our own F-Droid repository

<a href="https://fdroid.link/#https://www.tn3w.dev/fdroid/repo?fingerprint=B1CE6C90DFB89492C43564B469C305B2722B59E1D991F2C9FBF7E46A54A642F4"><img src=".github/assets/fdroid-repository.svg" width="160" align="right" alt="QR code that adds the latchat repository to F-Droid"></a>

New versions arrive here within minutes of their release, also where GitHub is blocked.

Scan the code with F-Droid, [open it on your phone](https://fdroid.link/#https://www.tn3w.dev/fdroid/repo?fingerprint=B1CE6C90DFB89492C43564B469C305B2722B59E1D991F2C9FBF7E46A54A642F4), or add the address under
Settings › Repositories:

```
https://www.tn3w.dev/fdroid/repo
```

<details>
<summary><b>Fingerprint and Tor</b></summary>

Compare the fingerprint before you add the repository:

```
B1CE6C90DFB89492C43564B469C305B2722B59E1D991F2C9FBF7E46A54A642F4
```

If tn3w.dev is blocked too, turn on Tor in F-Droid and use the onion address:

```
http://tn3wmey4zrmlzip7loemmmvu6tesuxe3vwmfd2u4rsbccla2a4qht5id.onion/fdroid/repo
```
</details>

## Run your own server

The app comes with a shared server. Your own needs very little: it keeps sealed messages
in memory, has no accounts, logs or database, and forgets everything when it restarts.
Apps then send undelivered messages again.

1. Start the server. It listens on `127.0.0.1:8006`, or on the address you pass to it.

   ```sh
   cargo run --release -p latchat-server
   ```

2. Point an onion service at it in the `torrc`. The last four lines keep strangers from
   exhausting its connections.

   ```
   HiddenServiceDir /var/lib/tor/latchat
   HiddenServicePort 80 127.0.0.1:8006
   HiddenServiceMaxStreams 4
   HiddenServiceMaxStreamsCloseCircuit 1
   HiddenServiceEnableIntroDoSDefense 1
   HiddenServicePoWDefensesEnabled 1
   ```

3. Allow the server and Tor many open files, for example 20,000.
4. To update the server, replace its file and run `kill -HUP` with its process ID. The new
   program takes over all messages in memory. A full server needs 1 GB for that moment.
5. Add the `.onion` address under Settings → Servers and hidden services. Your contacts
   follow on their own.

### Without any server

Under the same setting your phone can host a hidden service, and your contacts then
deliver straight to it. Add one, then remove the shared server. Know the trade-offs:

- If two phones both do this, they have to be online at the same time to exchange
  messages.
- There is no cover traffic, so an observer can see when you exchange messages.
- Whoever knows the address can keep others from reaching it, also contacts you have
  deleted. In that case, host a new service and remove the old one.

## Questions

<details>
<summary><b>Do I need to install Tor?</b></summary>

No. Tor and the WebTunnel client are part of the app. It asks the Tor Project for bridges
when you start it for the first time. You can also enter your own WebTunnel bridges.
</details>

<details>
<summary><b>How do I add somebody?</b></summary>

Create an invite and let them scan it, or send it over a channel you trust. It works once
and for 7 days. Whoever opens it first becomes your contact.
</details>

<details>
<summary><b>Can I use it on several devices?</b></summary>

Yes. An empty app joins yours with a one-time code, after you compared a number on both.
Your first device adds and removes the others, and contacts are told about every new one.
Old messages stay where they are, and a group is managed on the device that created it.
</details>

<details>
<summary><b>What if I forget my password?</b></summary>

Nobody can reset it. You can only erase everything and start again.
</details>

<details>
<summary><b>What happens while my phone is offline?</b></summary>

Messages wait on the server for up to 7 days. If they expire or the server restarts, the
app of the sender sends them again. It gives up after 30 days.
</details>

<details>
<summary><b>Why does it need no push service?</b></summary>

The app keeps its own connection through Tor in the background, so no company learns when
you get a message. That is why it asks to be left out of battery optimisation.
</details>

## For developers

latchat is one Rust package that does all the work, a small Rust server and an Android app
in Kotlin. [CONTRIBUTING.md](.github/CONTRIBUTING.md) has the architecture, the design
decisions and their reasons, the checks and the rules for changes.

---

<sub>
<a href="LICENSE">AGPL-3.0</a>, as libsignal requires ·
Built with <a href="https://github.com/signalapp/libsignal">libsignal</a>,
<a href="https://gitlab.torproject.org/tpo/core/arti">Arti</a> and
<a href="https://gitlab.torproject.org/tpo/anti-censorship/pluggable-transports/lyrebird">Lyrebird</a> ·
<a href=".github/SECURITY.md">Security</a> ·
<a href=".github/CHANGELOG.md">Changelog</a> ·
<a href=".github/CODE_OF_CONDUCT.md">Code of conduct</a><br>
latchat is not affiliated with Signal or the Tor Project.
</sub>
