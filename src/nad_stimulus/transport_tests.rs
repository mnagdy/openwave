//! Exercise real gRPC framing and deadlines over an in-memory pipe only.
use super::*;
use std::convert::Infallible;
use tonic::{
    body::BoxBody,
    codegen::{http, tokio_stream, BoxFuture, BoxStream, Poll, Service},
    server::{NamedService, ServerStreamingService},
    transport::Server,
    Response, Status,
};

#[derive(Clone, Copy)]
struct SimulatedM10 {
    delay: Duration,
}

impl NamedService for SimulatedM10 {
    const NAME: &'static str = "dio.endpoint.EndpointDevice";
}

impl ServerStreamingService<Bytes> for SimulatedM10 {
    type Response = Bytes;
    type ResponseStream = BoxStream<Bytes>;
    type Future = BoxFuture<Response<Self::ResponseStream>, Status>;
    fn call(&mut self, _: Request<Bytes>) -> Self::Future {
        let delay = self.delay;
        Box::pin(async move {
            let (tx, rx) = tokio::sync::mpsc::channel(2);
            tokio::spawn(async move {
                let _ = tx.send(Ok(Bytes::from_static(&[8, 1]))).await;
                tokio::time::sleep(delay).await;
                let _ = tx.send(Ok(Bytes::from_static(&[8, 2]))).await;
            });
            let stream: BoxStream<Bytes> =
                Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx));
            Ok(Response::new(stream))
        })
    }
}

impl Service<http::Request<BoxBody>> for SimulatedM10 {
    type Response = http::Response<BoxBody>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Self::Error>;
    fn poll_ready(&mut self, _: &mut std::task::Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, request: http::Request<BoxBody>) -> Self::Future {
        let service = *self;
        Box::pin(async move {
            assert_eq!(
                request.uri().path(),
                "/dio.endpoint.EndpointDevice/StartStimuli"
            );
            let mut expected = Request::new(());
            expected.set_timeout(PLAYBACK);
            assert_eq!(
                request.headers()["grpc-timeout"],
                expected
                    .metadata()
                    .get("grpc-timeout")
                    .unwrap()
                    .to_str()
                    .unwrap()
            );
            Ok(tonic::server::Grpc::new(RawCodec)
                .server_streaming(service, request)
                .await)
        })
    }
}

async fn simulated_stream(seconds: u64) -> Result<()> {
    let (client, server) = tokio::io::duplex(16 * 1024);
    let mut client = Some(client);
    let server = Server::builder()
        .add_service(SimulatedM10 {
            delay: Duration::from_secs(seconds),
        })
        .serve_with_incoming(tokio_stream::once(Ok::<_, std::io::Error>(server)));
    let task = tokio::spawn(server);
    let channel = Endpoint::from_static("http://in-memory.invalid")
        .connect_with_connector(tower::service_fn(move |_| {
            let io = client.take().map(hyper_util::rt::TokioIo::new);
            async move { io.ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected)) }
        }))
        .await?;
    let mut rpc = Rpc {
        grpc: tonic::client::Grpc::new(channel),
    };
    let result = rpc.play(&AtomicBool::new(false)).await;
    task.abort();
    result
}

#[tokio::test(start_paused = true)]
async fn delayed_completion_after_old_deadline_accepts_success_trailer() {
    simulated_stream(9).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn stalled_stream_reports_received_progress() {
    let e = simulated_stream(12).await.unwrap_err();
    assert!(format!("{e:#}").contains("updates received: 1"), "{e:#}");
}
