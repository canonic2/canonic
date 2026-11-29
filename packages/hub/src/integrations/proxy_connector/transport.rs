//! HTTP/1.1 over an already admitted, single-use private gateway stream.

use std::{
    io::{self, Read as _, Write as _},
    os::unix::net::UnixStream,
    sync::Mutex,
};
use ureq::{
    Agent, Error,
    config::Config,
    unversioned::{
        resolver::DefaultResolver,
        transport::{Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport},
    },
};

pub(super) fn agent(config: Config, stream: UnixStream) -> Agent {
    Agent::with_parts(
        config,
        Once(Mutex::new(Some(stream))),
        DefaultResolver::default(),
    )
}

#[derive(Debug)]
struct Once(Mutex<Option<UnixStream>>);

impl Connector for Once {
    type Out = GatewayStream;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _: Option<()>,
    ) -> Result<Option<Self::Out>, Error> {
        let stream = self
            .0
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .ok_or(Error::ConnectionFailed)?;
        Ok(Some(GatewayStream {
            stream,
            buffers: LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            ),
        }))
    }
}

struct GatewayStream {
    stream: UnixStream,
    buffers: LazyBuffers,
}

impl std::fmt::Debug for GatewayStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayStream").finish_non_exhaustive()
    }
}

impl Transport for GatewayStream {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        self.stream
            .set_write_timeout(timeout.not_zero().map(|duration| *duration))?;
        self.stream
            .write_all(&self.buffers.output()[..amount])
            .map_err(|error| timed(error, timeout))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        self.stream
            .set_read_timeout(timeout.not_zero().map(|duration| *duration))?;
        let amount = self
            .stream
            .read(self.buffers.input_append_buf())
            .map_err(|error| timed(error, timeout))?;
        self.buffers.input_appended(amount);
        Ok(amount != 0)
    }

    fn is_open(&mut self) -> bool {
        false
    }
}

fn timed(error: io::Error, timeout: NextTimeout) -> Error {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout(timeout.reason),
        _ => error.into(),
    }
}
