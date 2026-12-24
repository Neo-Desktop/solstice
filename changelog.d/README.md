# changelog.d

The entries for the next release, one file for each pull request. A pull request adds its own
file here and leaves `CHANGELOG.md` alone, so two pull requests never change the same lines.

A file is named after the pull request's branch (`fix/dis-high-address` is
`fix-dis-high-address.md`) and holds one or more sections, each a heading and its entries:

```markdown
### Fixes

- `solstice dis --address` refused the kernel's effective addresses ... (#180, @friedkiwi)
```

The headings are the changelog's: Highlights, Releases and models, Processor, Debugger and
tools, Clock, panel and service processor, Bus, workstations and storage, OS/400 V2, System/38,
Storage, Platforms, Build, Fixes, Testing. Each entry ends with the pull request's
number, added once the pull request has one.

A release runs `scripts/changelog.sh`, which prints the files gathered by section, puts that
under the release's heading in `CHANGELOG.md`, and deletes the files.
