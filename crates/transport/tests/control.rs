use remote_common::control::ControlMessage;
use remote_transport::{control::ControlChannel, Role, SessionKey};
use tokio::net::{TcpListener, TcpStream};

#[tokio::test]
async fn encrypted_control_preserves_chat_and_binary_file_chunks() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let key = SessionKey::from_bytes([42; 32]);
    let client = async {
        let stream = TcpStream::connect(address).await.unwrap();
        ControlChannel::connect(stream, Role::Initiator, &key)
            .await
            .unwrap()
    };
    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        ControlChannel::connect(stream, Role::Responder, &key)
            .await
            .unwrap()
    };
    let (mut client, mut server) = tokio::join!(client, server);
    let messages = [
        ControlMessage::Chat("hello".into()),
        ControlMessage::FileChunk {
            id: 9,
            offset: 0,
            data: vec![255; remote_common::control::FILE_CHUNK_BYTES],
        },
    ];
    for expected in messages {
        let (sent, received) = tokio::join!(client.send(&expected), server.receive());
        sent.unwrap();
        assert_eq!(received.unwrap(), expected);
    }
}
