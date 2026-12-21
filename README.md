# Wiremann Discord Rich Presence plugin

This native plugin displays the track currently playing in Wiremann as Discord
Rich Presence. It connects to the Discord desktop client's local IPC interface;
it does not use a bot token or send playback data to a web service.

## Setup

1. In the [Discord Developer Portal](https://discord.com/developers/applications),
   create an application and copy its Application ID.
2. Enable the plugin in Wiremann and open **Configure Discord RPC**.
3. Paste the Application ID and save it. Keep the Discord desktop client open
   while using Wiremann.

The presence includes the track title, artist, album when available, and
playback progress. Paused playback remains visible without a running timer;
stopped playback clears the presence. The plugin initializes from the current
playback snapshot and reconnects automatically if Discord restarts. The
Application ID is stored in Wiremann's user configuration directory.

## Building and releases

The plugin is built independently against the matching
`wiremann-plugin-api` revision. It uses the template repository's release
workflow to package target-specific binaries with ABI metadata and checksums.
Publishing a `vX.Y.Z` tag matching `plugin/Cargo.toml` releases the plugin and
updates its catalog entry in `wiremann/plugin-registry`.

The plugin is trusted native code running in the Wiremann process; it is not
sandboxed.
