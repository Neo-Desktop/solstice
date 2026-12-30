### Fixes

- A SIMH `.tap` without pad bytes mounted in the tape unit but was mis-read by the load-source reader wherever a record's length was odd. The tape unit and every reader of a tape's files now share one walk over its records, which also checks each record's trailer and tells padded from unpadded by the first odd-length record (#8, @dmjb)
- `init --factory-from`, `init --lan-code-from` and `media mk-s38-aipl-floppy` take an AWSTAPE `.aws` tape, as the tape unit and an IPL already did (#8, @dmjb)
