# Changelog

What changes for the people who use latchat. Versions follow
[Semantic Versioning](https://semver.org), and fixed vulnerabilities are named here.

## Unreleased

- Security:
  - Removing a stolen device also reaches contacts you met in a group first
  - Members of a group who are not your contacts can no longer find out at once whether
    you are online
  - Replies and reactions only appear below the message they were written for
  - Callers cannot cover the app by calling and hanging up again and again
  - Photos and videos of unknown type lose their location too
  - A manipulated audio file no longer closes the app
- Going back is fast and keeps the place in chats, also with the gesture
- Search all messages on the phone
- Delete single messages, your own ones for everybody
- Reply to a message
- This version can neither open the data of 0.1.0 nor exchange messages with it: uninstall
  0.1.0 first, which deletes its chats
- An invite that nobody has opened yet can be shown again from the list of chats
- The app is called LatChat, with a woven logo and pictures on empty screens

## 0.1.0 - 2026-12-27

The first version:

- Chats and groups with text, voice messages, pictures, videos and files up to 1 MB
- Emoji reactions, and polls in groups
- Voice and video calls, directly from phone to phone through Tor
- Every connection runs through a WebTunnel bridge and Tor
- End-to-end encryption with the Signal protocol, including post-quantum protection
- Safety numbers for contacts and whole groups
- Disappearing messages, app lock and lockdown mode
- Several devices per person
- Own servers, or hidden services on the phone instead of a server
