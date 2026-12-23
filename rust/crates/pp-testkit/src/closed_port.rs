use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
};

use tokio::net::{TcpListener, TcpSocket};

/// A loopback address that refuses every connection for as long as this value lives.
///
/// The socket stays bound and does not listen, so no other test or process can take the port.
/// A port that is bound and then released can go to another test's fake server.
#[derive(Debug)]
pub struct ClosedPort {
    socket: TcpSocket,
    address: SocketAddr,
}

impl ClosedPort {
    /// Binds a free loopback port. Leaves `SO_REUSEADDR` off: with it, Linux may give the port
    /// to another socket that also sets it.
    ///
    /// # Errors
    ///
    /// The error from creating or binding the socket.
    pub fn bind() -> io::Result<Self> {
        let socket = TcpSocket::new_v4()?;
        socket.bind((Ipv4Addr::LOCALHOST, 0).into())?;
        let address = socket.local_addr()?;
        Ok(Self { socket, address })
    }

    /// The refusing address.
    #[must_use]
    pub const fn address(&self) -> SocketAddr {
        self.address
    }

    /// `http://` and the refusing address, with no trailing slash.
    #[must_use]
    pub fn origin(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Starts accepting connections on the same address. Call it inside a Tokio runtime.
    ///
    /// # Errors
    ///
    /// The error from listening on the socket.
    pub fn listen(self) -> io::Result<TcpListener> {
        self.socket.listen(128)
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpStream;

    use super::*;

    #[tokio::test]
    async fn a_closed_port_refuses_and_stays_taken_until_it_listens() {
        let closed = ClosedPort::bind().unwrap();
        let address = closed.address();
        let refused = TcpStream::connect(address).await.unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused);
        let taken = TcpListener::bind(address).await.unwrap_err();
        assert_eq!(taken.kind(), io::ErrorKind::AddrInUse);

        let listener = closed.listen().unwrap();
        assert_eq!(listener.local_addr().unwrap(), address);
        TcpStream::connect(address).await.unwrap();
    }
}
