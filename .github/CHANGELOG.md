# Changelog

What changes for the people who use latchat. Versions follow
[Semantic Versioning](https://semver.org), and fixed vulnerabilities are named here.

## Unreleased

- This version can neither open the data of 0.1.0 nor exchange messages with it: uninstall
  0.1.0 first, which deletes its chats
- Security:
  - Removing a stolen device also reaches contacts you met in a group first, and those
    who were not connected yet
  - A lost device is told to erase itself even if it was linked more than a month ago
  - A stolen device can no longer add an invisible sender to a group
  - Media from your other devices also opens only on tap
  - The server of a stranger can no longer hold up messages to everybody else
  - Members of a group who are not your contacts can no longer find out at once whether
    you are online
  - Replies and reactions only appear below the message they were written for
  - Callers cannot cover the app by calling and hanging up again and again
  - Photos and videos of unknown type lose their location too
  - A manipulated audio file no longer closes the app
- Texts of new members arrive even if they are faster than the news about the member
- Members of a group whose devices connect only after the group arrived can write to each
  other
- Going back is fast and keeps the place in chats, also with the gesture
- Search all messages on the phone
- Open links in messages. The app first shows where they really lead and warns for three
  seconds that the website can see your IP address
- Mute single chats and groups
- Pin chats to the top of the list
- Texts you have not sent yet stay in their chat when you leave it
- Forward texts, voice messages, pictures and other files to several chats at once
- Edit texts you have sent. Reactions and quotes of the old text disappear
- Chats that stay open in the background no longer mark new messages as read, and show
  a notification again
- A new group opens at once
- Delete single messages, your own ones for everybody
- Reply to a message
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
