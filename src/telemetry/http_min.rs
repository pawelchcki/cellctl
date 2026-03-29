//! Tiny HTTP/1.1 client built on rustix sockets.
//!
//! Stub. The real impl writes a hand-rolled request buffer, reads chunked or
//! Content-Length-bounded responses, and surfaces transport errors. No hyper,
//! no reqwest — the base plan rejects both.
