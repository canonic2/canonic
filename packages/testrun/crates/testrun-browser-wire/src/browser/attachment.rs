//! Admitted socket ownership, independent of attachment policy.
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
pub trait SocketIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> SocketIo for T {}
pub type Socket = WebSocketStream<Box<dyn SocketIo>>;
