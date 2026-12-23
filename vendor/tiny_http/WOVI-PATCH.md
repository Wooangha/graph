# Wovi's tiny_http patch

Source: crates.io tiny_http 0.12.0, upstream commit
`212b1c45852fef2093dc1374875a9393c55eb4b9`, MIT OR Apache-2.0.
Both license files and the original README are included. The version is unchanged.

`EqualReader::drop` used to allocate all of the unread Content-Length at once.
Even an unauthenticated request rejected with 401 could therefore abort the
backend with an allocation failure. Upstream's current equal_reader.rs still
contains that allocation; 0.12.0 is the latest upstream release checked.

Local changes:

- Cleanup uses a fixed 16 KiB stack buffer and drains at most 24 MiB of unread
  body (above the planned 20 MiB attachment limit). A larger remainder is not
  read at all. Truncation and read errors also retire the connection.
- A shared flag checked **outside** the socket's buffered reader prevents leftover
  body bytes from becoming another request, including bytes already buffered.
  The normal connection lifecycle then shuts down the socket after the response.
- An unfinished chunked decoder retires the connection on drop instead of
  exposing unread chunks as HTTP request headers. Fully read chunked bodies and
  fully consumed or successfully drained fixed-length bodies keep keep-alive.
- Small bodies (at most 1 KiB) retain upstream's eager buffering. Cleanup of a
  stalled body within the discard limit can still block that request's thread,
  as before; this is not a general slow-client timeout or concurrency limit.
- Two upstream unused-code warnings are suppressed/removed for path builds.

The application's body size and attachment limits are unchanged. Integration
regressions in `src/remote/tests/body_cleanup.rs` exercise real loopback sockets;
EqualReader's unit tests also cover buffer size, discard budget and truncation.

Upstream checked: https://github.com/tiny-http/tiny-http/releases (0.12.0),
https://github.com/tiny-http/tiny-http/blob/e2215636a73c7c3ac2d0a59d607454591f2cb2ac/src/util/equal_reader.rs.
