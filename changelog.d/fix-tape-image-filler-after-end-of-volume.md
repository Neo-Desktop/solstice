### Fixes

- A SIMH `.tap` that carries filler after the tape's end of volume (two tape marks or more in a row) was refused by the tape unit: the walk now ends at the marks. The V2R3 and V3R2 tape sets on bitsavers end in about 240 bytes of repeated `FFFF 0000` and now mount as they are (#24)
