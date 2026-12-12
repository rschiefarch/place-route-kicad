# Entry for KiCad's package registry

The folder `packages/com.github.rschiefarch.place-route/` is the entry for the official KiCad Plugin and Content
Manager repository, <https://gitlab.com/kicad/addons/metadata>. It holds `metadata.json` (the package's metadata
plus the download address, checksum and sizes of release 0.4.0) and `icon.png` (64 x 64).

To submit: fork that repository on GitLab, copy the folder into its `packages/` folder, and open a merge request.
Their pipeline checks the entry; a KiCad maintainer then reviews it.

The entry belongs to one release file. After each new release the four `download_*` and `install_size` values
must be generated again from the published zip, and a new version entry added.

Not submitted yet (2026-12-12).
