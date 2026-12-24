# 5250 conformance vectors

The vectors of [the 5250 display-session specification](../5250-display-session.md): 203
files, one session each from power-on, in the format of its section 11.  Each file was
recorded on the reference of its section 0, item 6: IBM's 2661 workstation controller running
its own code, with a modelled display station behind it.  A vector is an observation of that
controller level.

| files | batch | the section that explains them |
|---|---|---|
| `p01`-`p30` | probes of single rules, first edition | 1-11 |
| `q02`-`q20` | second batch | 13 |
| `s01`-`s36` | third batch | 14 |
| `t01`-`t22`, `u01`-`u09`, `w01`-`w03`, `x-query-*` | fourth batch; the wide screen and the Query replies by model | 15, 16 |
| `v01`-`v14`, `w04`-`w06`, `y01`-`y03` | fifth batch; keys found on the reference keyboard | 19 |
| `z01`-`z14` | the book against the reference | 22 |
| `b01`-`b44` (no b29, b33, b43), `b01w`, seven of `c01`-`c11` | probes from SC30-3533 | 23 |
| `b46` | bytes below `40` in Write To Display data | 24 |

Display models: 3179-2 (24 x 80) unless the file's `model` line says 3180-2 (27 x 132, with a
message line), 3196-A1 or 5251-11.

Not published, because they replay screens of real systems: `r01`-`r04` and `b47`.
