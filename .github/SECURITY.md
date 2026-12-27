# Security policy

latchat is new and has had no independent audit.

## Supported versions

Only the latest [release](https://github.com/tn3w/latchat/releases/latest) is supported.

## Reporting a vulnerability

Report privately through
[GitHub Security Advisories](https://github.com/tn3w/latchat/security/advisories/new).
Please do not open a public issue.

Include the version or commit you looked at, steps to reproduce and what an attacker
gains. Expect a first reply within seven days.

Please wait up to 90 days before you publish details, or until a release has the fix, if
that is sooner. Vulnerabilities that somebody already exploits can be published after 7
days. The advisory is published together with the fix and names you, if you want that.

## What you can expect

- Nobody but the members of a chat can read its messages, files and calls.
- Your provider sees an ordinary HTTPS connection to a website, at a pace that does not
  depend on your messages.
- The server never learns your name, your contacts or your IP address.
- Your contacts do not learn your IP address, also not in calls.
- The database on your phone is encrypted. With an app lock it opens only with your
  password, fingerprint or screen lock.

latchat does not protect against somebody who controls your unlocked phone or Android
itself, or who watches both ends of a chat for long.

## How latchat is protected

Everything that comes from outside is untrusted:

| From outside | What could go wrong | Protection |
|---|---|---|
| Phone network, provider, state | They block Tor or see who writes when | WebTunnel looks like a website. Cover traffic and random clocks hide when you write |
| Server | It reads, repeats, drops or links messages | Signal protocol inside a sealed frame of one size, random mailbox addresses, decoys, separate circuits |
| Contacts and members of groups | Crafted messages, floods, a downgrade to weaker encryption | Sizes and counts are checked before storing. Sessions without post-quantum protection are refused |
| Admin of a group | Replaced keys of a member | One safety number for the whole group, which the apps also compare |
| Pictures, sound and videos | Crafted files attack the parser | They open only after a tap. Rust decodes pictures, software decoders in Android the rest |
| Somebody with your phone | They read the database | It is encrypted with a key from the Android keystore, and with your password if you set one |
| Other apps | They read the screen or catch invites | Screenshots are blocked, and no links are registered |

latchat has no cryptography of its own: it uses libsignal, rustls, Arti and the RustCrypto
packages. CodeQL and Semgrep check every change, the server is fuzzed, and dependencies
are checked for known vulnerabilities. The
[design decisions](CONTRIBUTING.md#design-decisions) explain each protection.

## Verify a release

The APKs are signed with the key whose certificate has this SHA-256:

```
12cb2b15585be75db59b687b0ca20851a75319727a4bb10f5e437a6344a726b9
```

```sh
apksigner verify --print-certs latchat.apk
gh attestation verify latchat.apk --repo tn3w/latchat
```

The second command proves that GitHub built the file from this repository.

- Releases are built from signed commits on `main`. Nobody can move or delete their tags
  or replace their files.
- The build runs without any key or cache. A second job only signs, and a third one, which
  has no key, publishes.
- The F-Droid repository has a key of its own, which the server does not have. Its
  fingerprint is in the [README](../README.md#our-own-f-droid-repository).
- `Cargo.lock`, `go.sum` and `verification-metadata.xml` pin the hash of every
  library. The build tools come from the runner of GitHub, Debian and the Android SDK.

## Known limits

The [limits](../README.md#limits) in the README and the
[known weaknesses](CONTRIBUTING.md#known-weaknesses) are already known. The reasons for
accepted advisories in dependencies are in [`osv-scanner.toml`](../osv-scanner.toml) and
[`android/gradle/osv-scanner.toml`](../android/gradle/osv-scanner.toml).
