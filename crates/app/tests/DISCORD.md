# Discord presence

The automated test drives the connection against a fake client. These steps need the Discord desktop client, signed in. What plays becomes visible to everyone who can see the account's profile, so use a test account if that matters. A second account shows what others see.

Put two tracks longer than 30 seconds with distinct titles in a temporary music directory, one of them with several artists and an album. Set `library.roots` in a temporary config to its absolute path. Run with `VINYLFOX_LOG=app=debug` and follow the log in the data directory.

1. Start the player and play a track. The profile stays as it was. Turn on "Discord 状态" in Settings: within a few seconds the profile shows "Listening to vinylfox" with the title, artists, album, the app's icon and a progress bar that agrees with the player. The member list shows the title.
2. Seek, then skip to the other track. The bar and the texts follow within about 4 seconds. Skip back and forth quickly: the profile settles on the last track, and the log shows no refused activity.
3. Pause: the activity disappears. Resume: it returns at the right position.
4. Play an online track: its cover replaces the icon.
5. Quit Discord while playing, then start it again. Playback goes on undisturbed, and the activity returns within about 15 seconds.
6. Turn the setting off: the activity disappears at once. Turn it on again, then quit with `q`: the activity disappears, and the log reports no shutdown over budget.
7. Play again, then kill the player with `kill -9` (Task Manager on Windows). The activity disappears.
