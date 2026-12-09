"""The web builds the desktop ships, shared by the stager, the manifest builder and the bundle checkers."""

# The measured static builds, by their bundle-manifest.json key. The Rust runtime
# serves the replacement UI from apps/ui/dist; nothing else under web/ ships
# except package.json for the version.
ARTIFACTS = {'replacement_frontend': 'apps/ui/dist'}
