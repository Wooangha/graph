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
  as before, on servers without `Limits`.
- Two upstream unused-code warnings are suppressed/removed for path builds.

The application's body size and attachment limits are unchanged. Integration
regressions in `src/remote/tests/body_cleanup.rs` exercise real loopback sockets;
EqualReader's unit tests also cover buffer size, discard budget and truncation.

Upstream checked: https://github.com/tiny-http/tiny-http/releases (0.12.0),
https://github.com/tiny-http/tiny-http/blob/e2215636a73c7c3ac2d0a59d607454591f2cb2ac/src/util/equal_reader.rs.

Phone-server limits (opt-in; the existing HTTP server remains unlimited):

- `Limits`, `Server::http_with_limits` and `from_listener_with_limits` opt into
  absolute head/body/write deadlines, an idle timeout, a header byte cap (431),
  a live-connection cap and a bounded unread-body cleanup budget. Limited
  listeners are plain HTTP only; TLS remains on the original server path.
- Limited connections process requests in order and wait for response and body
  cleanup before reading another head. Head time starts with the first byte,
  including bytes already buffered with an earlier request. Body time starts at
  the end of the head. Every socket read/write uses the remaining whole-phase
  budget; `WouldBlock` and `TimedOut` both become `TimedOut`.
- Idle expiry before/between requests closes silently. Head expiry and eager
  small-body expiry send 408; non-eager body readers receive `TimedOut` and the
  connection is retired. Writes, including internal error responses, have the
  same total write budget and shut down the socket on failure.
- After its last answer a limited connection ends only its own side, then drops
  what the client still sends until the client ends too, for at most 1 s and
  1 MiB, and only then closes. Closing over unread input resets the connection,
  and on Windows the client then loses an answer it hasn't read yet (seen in CI
  as a 431 cut off after its status line). `Server::close` doesn't wait for it.
  A client still sending more than that can lose the answer to a reset. The phone
  port doesn't use `upgrade`; before a limited server does, make `NotifyOnDrop`
  drop its stream before it notifies, or that drop can wait for this second.
- `Request::reject` flushes its response before bounded body cleanup and always
  closes. Limited ordinary unread fixed/chunked bodies use the same discard
  budget and body deadline, including chunk framing bytes. Upgrade headers do
  not bypass limited body cleanup. The unlimited 24 MiB cleanup and chunked behavior
  are unchanged.
- A per-server socket registry admits connections under the same lock used by
  `Server::close`. RAII guards remove finished sockets, including on unwind or
  worker-start failure. Over-cap sockets close immediately; a limited accept
  loop survives transient accept errors and failed worker creation.
- `Connection::abort` is `shutdown` plus, on Windows, `CancelIoEx`: there a read
  or write that is already blocked isn't ended by `shutdown` (seen in CI) and
  would keep its thread until the timeout. It is the crate's only `unsafe`, so
  `forbid(unsafe_code)` is `deny` on Windows and stays `forbid` elsewhere.
- `Server::close` stops acceptance and shuts down all tracked sockets without
  joining workers or waiting for port release. Limited-server drop calls it.
  Unlimited-server drop retains the original lifecycle, including responding
  to requests already handed to the application. Its sockets aren't registered,
  so a connection takes no more handles than before, and `close` only stops it
  from accepting.

CI loopback regressions live in `src/phone/limits_tests.rs`. The existing
`src/remote/tests/body_cleanup.rs` continues to cover the unlimited path.
