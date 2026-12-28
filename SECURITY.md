# Security

Please report a security problem privately, not in a public issue: on the repository's
**Security** tab, choose **Report a vulnerability**. Only the maintainers see the report.

Say which version or commit you ran, what an attacker has to control (a disk image, a tape file, a
snapshot, a network peer), and the steps that show the problem. Please do not attach IBM software,
install media, or disk images that contain them.

Fixes are made on `main` and go into the next release; earlier releases are not patched.

Of most interest are problems that reach the host from outside the emulated machine:

* a file Solstice reads (an image, a tape, a diskette, a snapshot, a `chassis.toml`);
* a network client or peer (the TN5250 consoles, the LAN port, Meridian);
* anything that lets the emulated machine reach host files or the network beyond what its
  `chassis.toml` declares.

The security of IBM's own operating systems running on the emulated machine is out of scope.
