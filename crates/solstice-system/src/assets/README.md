# The console's font

`3270-Regular.otf` is a subset of the 3270 font, version 3.0.1
(<https://github.com/rbanffy/3270font>), which the System/38 console window draws its screen
in. It holds only the characters that window can show: the 192 characters of EBCDIC code
page 037 from 0x40 to 0xFF (the screen shows a byte below 0x40 as a blank; 0xFF is U+009F,
which the font draws blank), plus `.notdef`. Everything else in the
full font is left out, including the Debian logo (U+F100) and the glyphs with no character
assigned. The glyphs that are kept have the same outlines, advances and metrics as in the full font.

The font is distributed under the BSD licence in `3270-LICENSE.txt`, which `NOTICE` at the top
of the repository also carries.

The font file's own metadata names a different licence: its name table, which the subset keeps
whole, gives the SIL Open Font License, Version 1.1 (name IDs 13 and 14). The upstream
repository's `LICENSE` file is the BSD licence above, and upstream applies the OFL only to its
FontForge source (`.sfd`), which is not shipped here. Both licences are permissive.

The subset was made with fontTools 4.69.1 from the full font's `3270-Regular.otf` (SHA-256
`7ccb75ebdb205898469c5d787ee4c41e824fefb2d02cb4c507b5f24efa69294f`):

```sh
pyftsubset 3270-Regular.otf --output-file=3270-Regular.otf.subset \
  --name-IDs='*' --name-languages='*' --notdef-outline \
  --unicodes="$(python3 -c "print(','.join('U+%04X' % ord(bytes([b]).decode('cp037'))
      for b in range(0x40, 0x100)))")"
```
