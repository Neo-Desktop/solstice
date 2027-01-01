### Processor

- The IMPI instructions CLCL and CLCR compare their operands a block at a time: a 64 KB compare is
  about 20 times faster. (#2, @Neo-Desktop)

### Storage

- Snapshots are written and read faster: their SHA-256 digests use the SHA instructions of x86-64
  and AArch64 CPUs, and blank pages are found with vector instructions. The state of a 256 MB
  machine is read and checked in a fifth of the time. Disk writes, sparse copies, the search of
  main store and the LAN port's checksums use vector instructions too,
  and the load source's compressed objects copy long matches whole
  ([vector instructions](docs/simd.md)). (#2, @Neo-Desktop)
