//! Tokio-serial-backed [`TransportFactory`] for the UPBv2.
//!
//! Opens the configured serial port at the configured baud rate and wraps
//! the resulting stream in a [`SerialFrameTransport`] with `\n` as the
//! frame terminator (UPBv2 replies are ASCII lines ending in CRLF; the codec
//! trims the `\r`).

use std::time::Duration;

use async_trait::async_trait;
use rusty_photon_shared_transport::{
    open_serial_port, FrameTransport, SerialFrameTransport, TransportError, TransportFactory,
};
use tracing::debug;

/// Maximum size of a single UPBv2 frame.
///
/// The longest reply we ever see is the 21-field PA status line (~70
/// characters); 256 bytes gives the device plenty of headroom and bounds
/// a misbehaving peer that streams without a terminator.
const MAX_FRAME_SIZE: usize = 256;

/// Real-hardware factory for the UPBv2 serial transport.
///
/// Captures the per-call configuration (port path, baud rate, timeout)
/// once at service-startup time so [`TransportFactory::open`] can be
/// retried by [`rusty_photon_shared_transport::SharedTransport`] without
/// the caller having to thread parameters through.
#[derive(Debug, Clone)]
pub struct Upbv2TransportFactory {
    port: String,
    baud_rate: u32,
    timeout: Duration,
}

impl Upbv2TransportFactory {
    pub fn new(port: impl Into<String>, baud_rate: u32, timeout: Duration) -> Self {
        Self {
            port: port.into(),
            baud_rate,
            timeout,
        }
    }
}

#[async_trait]
impl TransportFactory for Upbv2TransportFactory {
    async fn open(&self) -> Result<Box<dyn FrameTransport>, TransportError> {
        debug!(
            port = %self.port,
            baud = self.baud_rate,
            timeout = ?self.timeout,
            "opening UPBv2 serial transport"
        );

        // The shared opener owns the builder settings, the error
        // mapping, and the retry that rides out a handle the OS has not
        // finished releasing — see `open_serial_port`.
        let stream = open_serial_port(&self.port, self.baud_rate).await?;

        let transport = SerialFrameTransport::new(stream, b'\n', MAX_FRAME_SIZE)
            .with_read_timeout(self.timeout)
            .with_write_timeout(self.timeout);
        Ok(Box::new(transport))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::{Arc, Mutex};

    use rusty_photon_shared_transport::{Hooks, SessionError, SharedTransport};

    use super::*;
    use crate::codec::{Upbv2Codec, Upbv2CodecError, Upbv2Response};
    use crate::protocol::Upbv2Command;

    /// Hands out one transport, once.
    struct OneTransport(Mutex<Option<Box<dyn FrameTransport>>>);

    #[async_trait]
    impl TransportFactory for OneTransport {
        async fn open(&self) -> Result<Box<dyn FrameTransport>, TransportError> {
            Ok(self.0.lock().unwrap().take().expect("opened once"))
        }
    }

    /// A transport framed as the factory frames the port, whose far end
    /// plays a box that answers each command line with the next of
    /// `replies`, each written in one piece.
    fn a_box_answering(replies: Vec<&'static [u8]>) -> Arc<OneTransport> {
        let (far, near) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let mut far = tokio::io::BufReader::new(far);
            let mut line = Vec::new();
            for reply in replies {
                line.clear();
                match tokio::io::AsyncBufReadExt::read_until(&mut far, b'\n', &mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                tokio::io::AsyncWriteExt::write_all(far.get_mut(), reply)
                    .await
                    .unwrap();
            }
        });
        let transport: Box<dyn FrameTransport> =
            Box::new(SerialFrameTransport::new(near, b'\n', MAX_FRAME_SIZE));
        Arc::new(OneTransport(Mutex::new(Some(transport))))
    }

    #[tokio::test]
    async fn a_boot_state_reply_the_box_sends_as_two_frames_does_not_answer_the_requests_after_it()
    {
        // The box answers one `PS` with a frame whose boot flags do not
        // parse and a second frame behind it. Each request after it reads
        // its own reply, the last `PS` included: its 6 V is the box's
        // answer, not the 12 V of the frame that was left on the line.
        let factory = a_box_answering(vec![
            b"PS:13:6\r\nPS:1111:12\r\n",
            b"UPB2:12.7:0.0:0:40.9:32:20.9:0010:110001:0:0:0:0:0:0:0:0:0:0:0000000:1\r\n",
            b"0.17:14.56:184.93:305389357\r\n",
            b"PS:110:6\r\n",
        ]);
        let transport = SharedTransport::new(factory, Upbv2Codec, Hooks::noop());
        let session = transport.acquire().await.unwrap();

        let err = session.request(Upbv2Command::BootState).await.unwrap_err();
        assert!(
            matches!(err, SessionError::Codec(Upbv2CodecError::Parse(_))),
            "got {err:?}"
        );

        let status = session.request(Upbv2Command::Status).await.unwrap();
        assert!(matches!(status, Upbv2Response::Status(_)), "{status:?}");
        let power = session
            .request(Upbv2Command::PowerConsumption)
            .await
            .unwrap();
        assert!(
            matches!(power, Upbv2Response::PowerConsumption(_)),
            "{power:?}"
        );
        let boot = session.request(Upbv2Command::BootState).await.unwrap();
        let Upbv2Response::BootState(boot) = boot else {
            panic!("expected BootState, got {boot:?}");
        };
        assert_eq!(boot.variable_volts, 6);

        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn factory_open_nonexistent_port_returns_open_error() {
        let factory =
            Upbv2TransportFactory::new("/dev/nonexistent_port_12345", 9600, Duration::from_secs(1));
        match factory.open().await {
            Err(TransportError::Open(_)) => {
                // Only the variant is this factory's to pin: the
                // opening — and keeping the underlying
                // `tokio_serial::Error` rather than its text — belongs
                // to `open_serial_port`, and is asserted there where
                // the type can be named.
            }
            Err(other) => panic!("expected TransportError::Open, got {other:?}"),
            Ok(_) => panic!("expected error opening nonexistent port"),
        }
    }
}
