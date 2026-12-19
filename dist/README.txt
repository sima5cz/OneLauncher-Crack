OneClient 2.16.0 (offline/cracked + shared skins + updater)

Files
- OneClient-2.16.0-x64-setup.exe : installer (recommended)
- OneClient-2.16.0-x64.exe       : portable launcher executable

Install
1. Run the setup exe. It is unsigned, so Windows SmartScreen may warn: choose
   "More info" -> "Run anyway".
2. If the installer asks for "Microsoft Visual C++ Redistributable x64 14.40+",
   install that from Microsoft and run setup again (it is not bundled).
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
   Vanilla instances cannot load custom skins.
5. The Skins page also lists each instance and lets you enable/disable the
   source or install CustomSkinLoader manually.
6. Shared skins rely on third-party free services (pomf2.lain.la image host and
   mantledb.sh registry); if one is down, publishing will show an error.

Updates (Settings -> Launcher -> Updates)
- "Check for updates" checks for a newer launcher release and, if found, asks
  to download and install it in place.
- "Install update file..." lets you choose a newer OneClient setup exe and runs
  it in place.
- Instances, worlds, mods, configs, accounts, settings and cached skins live in
  the OneClient data folder (separate from program files), so updating the
  launcher keeps them all. Only program files are replaced.
- Set ONECLIENT_UPDATER_ENDPOINT to point the checker at a custom latest.json.
