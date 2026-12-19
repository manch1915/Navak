use super::*;
use navak_ipc::framing::{DEFAULT_MAX_FRAME_BYTES, DelimitedFrame, decode_object};
use tokio::io::{AsyncWriteExt as _, BufReader};

async fn accept_frame(transport: impl FrameTransport) -> StatusCode {
    let limit = DEFAULT_MAX_FRAME_BYTES;
    match transport.receive(limit).await {
        Ok(Some(bytes)) if decode_object::<serde_json::Value>(bytes.as_ref(), limit).is_ok() => {
            StatusCode::OK
        }
        Err(FrameError::TooLarge { .. }) => StatusCode::PAYLOAD_TOO_LARGE,
        _ => StatusCode::BAD_REQUEST,
    }
}

async fn pipe_status(frame: &[u8]) -> StatusCode {
    let name = format!(r"\\.\pipe\navak-frame-test-{}", uuid::Uuid::new_v4());
    let server = navak_ipc::server::create_instance(&name, true).unwrap();
    let mut writer = tokio::net::windows::named_pipe::ClientOptions::new()
        .open(&name)
        .unwrap();
    server.connect().await.unwrap();
    let mut reader = BufReader::new(server);
    let mut buffer = Vec::new();
    let write = async {
        writer.write_all(frame).await.unwrap();
        writer.write_all(b"\n").await.unwrap();
    };
    let (status, ()) = tokio::join!(
        accept_frame(DelimitedFrame::new(&mut reader, &mut buffer)),
        write
    );
    status
}

async fn http_status(frame: Vec<u8>) -> StatusCode {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = async {
        let (socket, _) = listener.accept().await.unwrap();
        let service = hyper::service::service_fn(|request: Request<Incoming>| async move {
            let status = accept_frame(HttpFrame(request.into_body())).await;
            Ok::<_, Infallible>(
                Response::builder()
                    .status(status)
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
        });
        hyper::server::conn::http1::Builder::new()
            .keep_alive(false)
            .serve_connection(TokioIo::new(socket), service)
            .await
            .unwrap();
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client.post(format!("http://{address}/")).body(frame);
    let ((), reply) = tokio::join!(server, request.send());
    reply.unwrap().status()
}

#[tokio::test]
async fn real_named_pipe_and_http_body_agree_at_the_protocol_limit() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let limit = DEFAULT_MAX_FRAME_BYTES;
    let object = br#"{"id":7}"#;
    for (start, size, expected) in [
        (object.as_slice(), object.len(), StatusCode::OK),
        (b"[]".as_slice(), 2, StatusCode::BAD_REQUEST),
        (object.as_slice(), limit, StatusCode::OK),
        (object.as_slice(), limit + 1, StatusCode::PAYLOAD_TOO_LARGE),
    ] {
        let mut bytes = start.to_vec();
        bytes.resize(size, b' ');
        assert_eq!(pipe_status(&bytes).await, expected, "pipe, {size} bytes");
        assert_eq!(http_status(bytes).await, expected, "HTTP, {size} bytes");
    }
}
