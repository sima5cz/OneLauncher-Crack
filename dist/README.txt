OneClient 2.17.0 (offline/cracked + shared skins + offline social + in-app server hosting)

Files
- OneClient-2.17.0-x64-setup.exe : installer (recommended; same file the auto-updater downloads)
- Online release: https://github.com/sima5cz/OneLauncher-Crack/releases/latest

Install
1. Run the setup exe. It is signed for the in-app updater, not with an Authenticode
   certificate, so Windows SmartScreen may warn: choose "More info" -> "Run anyway".
2. If the installer asks for "Microsoft Visual C++ Redistributable x64 14.40+",
   install that from Microsoft and run setup again.
3. Launch OneClient. On the account screen choose "Add offline" and enter a
   3-16 character username (letters, digits, underscore). No Microsoft account
   is needed.

Skins (Skins tab in the left sidebar)
1. Pick your account, choose a 64x64 or 64x32 PNG skin (or Steve/Alex preset),
   select Classic or Slim, then press "Save & publish skin".
2. The PNG is uploaded to a public image host and a public profile is written
   for your username, so the skin is not local-only.
3. OneClient enables the shared skin source in every modded instance and
   installs CustomSkinLoader automatically through Modrinth.
4. Other OneClient players: open Skins and press "Enable" (or "Enable on all
   modded"). Their modded instance then loads published skins for usernames.
5. CustomSkinLoader.json keeps a MojangAPI lookup behind the OneClient sources
   when you have no sources of your own, so players on real Mojang accounts
   still show their own skins next to shared OneClient skins.
6. Shared skins rely on third-party free services (pomf2.lain.la image host and
   mantledb.sh registry); if one is down, publishing will show an error.

Offline friends, DMs and parties
- Offline/cracked accounts can add friends by username, chat in DMs and create
  or join parties without a Microsoft account.
- Sync uses a public relay topic on ntfy.sh. There is no real account auth on
  that public topic: identities are derived from the username and can be
  spoofed, and events are visible to anyone who knows the topic.
- ntfy.sh public limits apply (~250 publishes/day/IP, ~12h event retention),
  so old messages eventually disappear and presence is approximate.

Server hosting (Server tab in the left sidebar)
1. Open Server, pick a vanilla Minecraft version (default 26.4.1) and press
   Download/Start. OneClient downloads the Mojang server jar, verifies its
   SHA-1 and writes server.properties / eula.txt in the data folder.
2. The Server page shows server status, players, console log and command input,
   and lets you edit port (default 25565), memory, max players, MOTD, difficulty,
   gamemode, online-mode, PvP, whitelist and EULA.
3. Share your local IP:port with players on your LAN, or the public IP:port
   with friends over the internet. Direct internet join requires manually
   forwarding TCP 25565 (or your chosen port) on your router and allowing it in
   Windows Firewall; OneClient does not do UPnP/NAT traversal or tunneling yet.
4. The Server page can turn online-mode off (the default) so cracked friends
   can join directly, or on for only genuine Mojang accounts.
5. Currently only vanilla Java servers are supported; modded loaders are not
   installed by the server panel yet.

Updates (Settings -> Launcher -> Updates)
- Auto-update and "Check for updates" use
  https://github.com/sima5cz/OneLauncher-Crack/releases/latest/download/latest.json
  and verify the download with the fork's built-in key.
- "Install update file..." lets you choose a newer OneClient setup exe and runs
  it in place.
- Instances, worlds, mods, configs, accounts, settings and cached skins live in
  the OneClient data folder (separate from program files), so updating keeps
  them all. Only program files are replaced.
- Set ONECLIENT_UPDATER_ENDPOINT to point the checker at a custom latest.json,
  or ONECLIENT_DISABLE_AUTOUPDATE=1 to disable automatic updates.
