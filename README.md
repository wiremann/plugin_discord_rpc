# Wiremann native plugin template

Use this repository as the starting point for a native Wiremann plugin
repository. The plugin depends on `wiremann-plugin-api` from the Wiremann Git
repository. The included workflow builds the plugin independently against the
selected Wiremann release's API revision, Rust toolchain and dependency lock.
It packages one archive per supported target and publishes a GitHub Release
tagged for both plugin and Wiremann versions.

1. Create a new repository from this template, or copy its contents into one.
2. Replace the template plugin ID, display metadata, crate name and event list
   in `plugin/`.
3. Enable GitHub's template repository option if you want others to create
   plugins from your customized starter.
4. Add a fine-grained personal access token as the repository secret
   `PLUGIN_REGISTRY_TOKEN`. Give it **Contents: Read and write** access only to
   `wiremann/plugin-registry`.
5. Push a `vX.Y.Z` tag matching the plugin crate version in `plugin/Cargo.toml`,
   or manually run **Build plugin release**. The workflow can also be triggered
   with `repository_dispatch` event `wiremann_release`.

The workflow builds only this plugin repository; it does not copy the plugin
into the Wiremann workspace. It selects the matching `wiremann-plugin-api` Git
tag, seeds dependency resolution from that Wiremann release's lockfile and
verifies the compiled ABI fingerprint against the release metadata. Plugins
must not add a direct GPUI dependency; use the API crate's GPUI re-export for
UI.

Release assets are named with the Wiremann version, plugin version and Rust
target. After publishing, the workflow uses the package manifests, ABI data and
checksums to update the plugin's entry in `wiremann/plugin-registry/catalog.json`.
The template repository itself skips catalog updates; plugins created from it
are listed as community plugins. ListenBrainz is listed as an official plugin.
When updating an existing plugin version, artifacts for older Wiremann releases
are retained. A new plugin version replaces its previous catalog artifacts.

If your plugin manifest sets `icon = "icon.png"`, place that file in
`plugin/icon.png`. The release workflow includes it in the package archive.

This template does not make plugins sandboxed. Installed plugins are trusted
native code running inside Wiremann.
