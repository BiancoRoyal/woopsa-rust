//! Connections that do not stay open without use.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::Sleep;

use super::ServerLimits;
use super::limits::{Place, Places};

/// How much is handed to the system at once. Windows accepts a single write of
/// any size, so a client that reads nothing would go unnoticed.
const WRITE_SIZE: usize = 64 * 1024;

/// Fails when the client does not read its answers, which would otherwise stay
/// in memory for as long as it likes.
pub(super) struct Connection<Stream> {
    stream: Stream,
    /// Runs while the client accepts nothing.
    stalled: Option<Pin<Box<Sleep>>>,
    /// How long that may last.
    timeout: Duration,
    _place: Option<Place>,
}

impl<Stream> Connection<Stream> {
    fn limit<T>(
        &mut self,
        context: &mut Context<'_>,
        result: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if result.is_ready() {
            self.stalled = None;
            return result;
        }
        let timeout = self.timeout;
        let stalled = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(timeout)));
        ready!(stalled.as_mut().poll(context));
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
}

impl<Stream: AsyncRead + Unpin> AsyncRead for Connection<Stream> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl<Stream: AsyncWrite + Unpin> AsyncWrite for Connection<Stream> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let data = &data[..data.len().min(WRITE_SIZE)];
        let result = Pin::new(&mut self.stream).poll_write(context, data);
        self.limit(context, result)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        if data.iter().map(|part| part.len()).sum::<usize>() > WRITE_SIZE {
            let first = data.iter().find(|part| !part.is_empty());
            return self.poll_write(context, first.map_or(&[], |part| part));
        }
        let result = Pin::new(&mut self.stream).poll_write_vectored(context, data);
        self.limit(context, result)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

/// Turns accepted streams into [`Connection`]s, as long as there are places.
#[derive(Clone)]
pub(super) struct Acceptor {
    places: Places,
    timeout: Duration,
}

impl Acceptor {
    pub(super) fn new(limits: &ServerLimits) -> Self {
        Acceptor {
            places: Places::new(limits),
            timeout: limits.write_timeout,
        }
    }

    fn connection(&self, stream: TcpStream) -> io::Result<Connection<TcpStream>> {
        let place = self.places.take(stream.peer_addr()?.ip());
        if place.is_none() {
            return Err(io::Error::other("Too many connections"));
        }
        // Answers are written at once; waiting for more would only delay them.
        stream.set_nodelay(true)?;
        Ok(Connection {
            stream,
            stalled: None,
            timeout: self.timeout,
            _place: place,
        })
    }
}

impl<S> axum_server::accept::Accept<TcpStream, S> for Acceptor {
    type Stream = Connection<TcpStream>;
    type Service = S;
    type Future = std::future::Ready<io::Result<(Connection<TcpStream>, S)>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        let connection = self.connection(stream);
        std::future::ready(connection.map(|connection| (connection, service)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::WoopsaObject;
    use crate::server::{SubscriptionConfig, build_router, serve_http_with};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

    fn impatient() -> ServerLimits {
        ServerLimits {
            write_timeout: WRITE_TIMEOUT,
            ..ServerLimits::default()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_client_is_served_as_long_as_it_reads() {
        let (stream, mut client) = tokio::io::duplex(10);
        let mut connection = Connection {
            stream,
            stalled: None,
            timeout: WRITE_TIMEOUT,
            _place: None,
        };
        let writing = tokio::spawn(async move { connection.write_all(&[7; 200]).await });
        let mut buffer = [0; 10];
        for _ in 0..10 {
            tokio::time::sleep(WRITE_TIMEOUT * 9 / 10).await;
            client.read_exact(&mut buffer).await.unwrap();
        }
        tokio::time::sleep(WRITE_TIMEOUT * 2).await;
        let error = writing.await.unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[tokio::test]
    async fn large_answers_are_written_in_pieces() {
        let (stream, mut client) = tokio::io::duplex(WRITE_SIZE * 10);
        let mut connection = Connection {
            stream,
            stalled: None,
            timeout: WRITE_TIMEOUT,
            _place: None,
        };
        let large = vec![7; WRITE_SIZE * 3];
        assert_eq!(connection.write(&large).await.unwrap(), WRITE_SIZE);
        let parts = [&[][..], &[1; 10], &large].map(io::IoSlice::new);
        assert_eq!(connection.write_vectored(&parts).await.unwrap(), 10);
        let parts = [&large[..], &[1; 10]].map(io::IoSlice::new);
        assert_eq!(connection.write_vectored(&parts).await.unwrap(), WRITE_SIZE);
        drop(connection);
        let mut received = Vec::new();
        client.read_to_end(&mut received).await.unwrap();
        let expected = [&large[..WRITE_SIZE], &[1; 10], &large[..WRITE_SIZE]].concat();
        assert!(received == expected);
    }

    fn large_answer() -> axum::Router {
        let mut root = WoopsaObject::root();
        root.add_property_const("Text", "x".repeat(20_000_000).into());
        build_router(root, SubscriptionConfig::default(), true, true).1
    }

    /// Stops reading for a while; the answer must have been given up by then.
    async fn assert_dropped(client: reqwest::Client, base: &str) {
        let answer = client.get(format!("{base}/woopsa/read/Text")).send().await;
        let answer = answer.unwrap();
        tokio::time::sleep(WRITE_TIMEOUT * 4).await;
        assert!(answer.bytes().await.is_err());
    }

    #[tokio::test]
    async fn answers_nobody_reads_are_dropped() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { serve_http_with(listener, large_answer(), &impatient()).await });
        assert_dropped(reqwest::Client::new(), &base).await;
    }

    // reqwest speaks TLS only with the feature `client`
    #[cfg(all(feature = "tls", feature = "client"))]
    #[tokio::test]
    async fn answers_nobody_reads_are_dropped_with_tls() {
        use crate::server::{generate_self_signed_cert, serve_tls_with};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("https://{}", listener.local_addr().unwrap());
        let (key, certificate) = generate_self_signed_cert(&["127.0.0.1"]).unwrap();
        let roots = reqwest::Certificate::from_pem_bundle(certificate.as_bytes()).unwrap();
        tokio::spawn(async move {
            serve_tls_with(
                listener,
                large_answer(),
                key.as_bytes(),
                certificate.as_bytes(),
                &impatient(),
            )
            .await
        });
        let client = reqwest::Client::builder().tls_certs_only(roots).build();
        assert_dropped(client.unwrap(), &base).await;
    }
}
