# Contributing to Solstice

The guide is [docs/contributing.md](docs/contributing.md): how to build and test, how a change is
described, and how the changelog is kept. The parts a first pull request most often needs:

* **No vendor material.** No code, data, manual text or panel text from IBM's software goes into
  the repository, an issue or a pull request
  ([the rule](docs/contributing.md#no-vendor-material)).
* **A changelog entry** is a file in `changelog.d/`, not an edit to `CHANGELOG.md`
  ([how](docs/contributing.md#the-changelog)).
* **A change to the machine** carries the result of a QA pass run on your own machine with your
  own media ([how](docs/testing.md#a-qa-pass-for-a-pull-request)).

A security problem is reported privately: see [SECURITY.md](SECURITY.md).
