//! Real unary gRPC frames over an in-memory duplex stream. No player access.
use super::*;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use tonic::{
    body::BoxBody,
    codegen::{http, tokio_stream, BoxFuture, Poll, Service},
    server::{NamedService, UnaryService},
    transport::Server,
    Response, Status,
};

#[derive(Default)]
struct State {
    active: Option<u8>,
    changed_id: bool,
    replace_after_active_read: bool,
    replaced: bool,
    deleted: Option<u8>,
    ignored: bool,
    rejected: bool,
    side_effect: bool,
    writes: Vec<u8>,
}
#[derive(Clone)]
struct ServerState(Arc<Mutex<State>>);
impl NamedService for ServerState {
    const NAME: &'static str = "dio.endpoint.EndpointDevice";
}
struct Method(ServerState, String);
impl UnaryService<Bytes> for Method {
    type Response = Bytes;
    type Future = BoxFuture<Response<Bytes>, Status>;
    fn call(&mut self, request: Request<Bytes>) -> Self::Future {
        let path = self.1.clone();
        let shared = self.0.clone();
        Box::pin(async move {
            let mut s = shared.0.lock().unwrap();
            let body = request.into_inner();
            let slot = || {
                assert_eq!(body.len(), 2);
                assert_eq!(body[0], 8);
                body[1]
            };
            let reply = match path.as_str() {
                "/dio.endpoint.EndpointDevice/GetDeviceInfo" => {
                    let mut d =
                        b"\x0a\x03NAD\x12\x04Room\x1a\x03M10\x22\x01a\x28\x02\x38\x05".to_vec();
                    if s.changed_id {
                        d[18] = b'b';
                    }
                    d
                }
                "/dio.endpoint.EndpointDevice/GetSlotInfo" => {
                    let i = slot();
                    let mut d = if i == 0 { vec![] } else { vec![8, i] };
                    d.extend([32, 2, 40, 2, 72, 1]);
                    if i != 2 && s.deleted != Some(i) {
                        // Intentionally identical names. Identity must include UUID.
                        d.extend(b"\x12\x04Test\x1a\x0aDirac Live");
                        let id = if (s.replaced && i == 0)
                            || (s.side_effect && i == 3 && s.deleted.is_some())
                        {
                            99
                        } else {
                            i + 1
                        };
                        d.extend([80, 123, 90, 2, 8, id]);
                    }
                    d
                }
                "/dio.endpoint.EndpointDevice/GetOperationMode" => {
                    if s.active.is_some() {
                        vec![24, 1]
                    } else {
                        vec![]
                    }
                }
                "/dio.endpoint.EndpointDevice/GetActiveSlot" => {
                    if s.replace_after_active_read {
                        s.replaced = true;
                    }
                    match s.active.unwrap() {
                        0 => vec![],
                        i => vec![8, i],
                    }
                }
                "/dio.endpoint.EndpointDevice/DeleteSlot" => {
                    let i = slot();
                    assert!(i < 3);
                    s.writes.push(i);
                    if s.rejected {
                        return Err(Status::unimplemented("unsupported"));
                    }
                    if !s.ignored {
                        s.deleted = Some(i);
                    }
                    vec![]
                }
                _ => panic!("Unexpected RPC {path}"),
            };
            Ok(Response::new(Bytes::from(reply)))
        })
    }
}
impl Service<http::Request<BoxBody>> for ServerState {
    type Response = http::Response<BoxBody>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Self::Error>;
    fn poll_ready(&mut self, _: &mut std::task::Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, req: http::Request<BoxBody>) -> Self::Future {
        let method = Method(self.clone(), req.uri().path().to_owned());
        Box::pin(async move {
            Ok(tonic::server::Grpc::new(nad_v2::RawCodec)
                .unary(method, req)
                .await)
        })
    }
}

async fn fixture(active: Option<u8>) -> Result<(Client, Arc<Mutex<State>>, Snapshot)> {
    let shared = Arc::new(Mutex::new(State {
        active,
        ..Default::default()
    }));
    let (client, server) = tokio::io::duplex(16 * 1024);
    let mut client = Some(client);
    tokio::spawn(
        Server::builder()
            .add_service(ServerState(shared.clone()))
            .serve_with_incoming(tokio_stream::once(Ok::<_, std::io::Error>(server))),
    );
    let channel = Endpoint::from_static("http://in-memory.invalid")
        .connect_with_connector(tower::service_fn(move |_| {
            let io = client.take().map(hyper_util::rt::TokioIo::new);
            async move { io.ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected)) }
        }))
        .await?;
    let mut client = Client(tonic::client::Grpc::new(channel));
    let snapshot = client.snapshot().await?;
    Ok((client, shared, snapshot))
}

#[tokio::test]
async fn removes_only_confirmed_zero_index_and_verifies_all_others() -> Result<()> {
    let (mut client, state, initial) = fixture(Some(1)).await?;
    let list = PlayerFilters {
        endpoint: "127.0.0.1:5000".parse()?,
        snapshot: initial,
    };
    assert_eq!(
        list.rows()
            .map(|r| (r.index, r.active, r.removable))
            .collect::<Vec<_>>(),
        vec![(0, false, true), (1, true, false)]
    );
    let after = client.remove(&list.snapshot, 0).await?;
    assert!(after.slots[0].name.is_empty());
    assert_eq!(after.active, Some(1));
    assert_eq!(state.lock().unwrap().writes, [0]);
    Ok(())
}
#[tokio::test]
async fn rejects_active_empty_internal_and_missing_identifiers_without_writing() -> Result<()> {
    let (mut client, state, mut initial) = fixture(Some(0)).await?;
    for i in [0, 2, 3, 4, u32::MAX] {
        assert!(client.remove(&initial, i).await.is_err());
    }
    assert!(Rpc::Delete(3).request().is_err());
    initial.slots[1].uuid = None;
    assert!(initial.check_target(1).is_err());
    initial.slots[1].uuid = initial.slots[0].uuid;
    assert!(initial.check_target(1).is_err());
    assert!(state.lock().unwrap().writes.is_empty());
    Ok(())
}
#[tokio::test]
async fn changed_player_uuid_or_active_selection_aborts_before_write() -> Result<()> {
    for case in 0..4 {
        let (mut client, state, initial) = fixture(Some(1)).await?;
        {
            let mut s = state.lock().unwrap();
            match case {
                0 => s.changed_id = true,
                1 => s.replaced = true,
                2 => s.replace_after_active_read = true,
                _ => s.active = Some(0),
            }
        }
        assert!(client.remove(&initial, 0).await.is_err());
        assert!(state.lock().unwrap().writes.is_empty());
    }
    Ok(())
}
#[tokio::test]
async fn no_retry_on_rejection_ignored_deletion_or_other_slot_change() -> Result<()> {
    for case in 0..3 {
        let (mut client, state, original) = fixture(None).await?;
        {
            let mut s = state.lock().unwrap();
            match case {
                0 => s.rejected = true,
                1 => s.ignored = true,
                _ => s.side_effect = true,
            }
        }
        assert!(client.remove(&original, 1).await.is_err());
        assert_eq!(state.lock().unwrap().writes, [1]);
    }
    Ok(())
}
