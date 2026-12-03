//! The TCP and serial factories: one `#`-framed stream transport over
//! either. Over TCP the controller adds a line feed after its replies,
//! which the transport drops as reply filler where a reply begins.

use std::time::Duration;

use async_trait::async_trait;
use rusty_photon_shared_transport::{
    open_serial_port, open_tcp_stream, FrameTransport, SerialFrameTransport, TransportError,
    TransportFactory,
};

use crate::codec::MAX_FRAME;
use crate::config::Link;

/// Opens the configured link on every open: the start, and each attempt of
/// the reconnect supervisor.
#[derive(Debug, Clone)]
pub struct LinkFactory {
    link: Link,
    read_timeout: Duration,
}

impl LinkFactory {
    /// A factory for `link` whose replies are awaited for `read_timeout`,
    /// which also bounds a TCP connection's open.
    #[must_use]
    pub const fn new(link: Link, read_timeout: Duration) -> Self {
        Self { link, read_timeout }
    }
}

#[async_trait]
impl TransportFactory for LinkFactory {
    async fn open(&self) -> Result<Box<dyn FrameTransport>, TransportError> {
        match &self.link {
            Link::Tcp { host, port } => {
                let stream = open_tcp_stream(host, *port, self.read_timeout).await?;
                Ok(Box::new(
                    SerialFrameTransport::new(stream, b'#', MAX_FRAME)
                        .with_read_timeout(self.read_timeout)
                        .with_reply_filler(b"\n"),
                ))
            }
            Link::Serial { port, baud_rate } => {
                let stream = open_serial_port(port, *baud_rate).await?;
                Ok(Box::new(
                    SerialFrameTransport::new(stream, b'#', MAX_FRAME)
                        .with_read_timeout(self.read_timeout),
                ))
            }
        }
    }
}
