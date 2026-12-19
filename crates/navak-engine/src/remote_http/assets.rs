use super::{Bytes, Reply, StatusCode, response};

macro_rules! asset {
    ($mime:literal, $name:literal) => {
        (
            $mime,
            include_bytes!(concat!("../../../../web/phone/", $name)).as_slice(),
        )
    };
}

pub(super) fn get(path: &str) -> Option<Reply> {
    let (mime, bytes) = match path {
        "/" | "/pair" | "/index.html" => asset!("text/html; charset=utf-8", "index.html"),
        "/app.css" => asset!("text/css; charset=utf-8", "app.css"),
        "/sw.js" => asset!("text/javascript; charset=utf-8", "sw.js"),
        "/js/notices.js" => asset!("text/javascript; charset=utf-8", "js/notices.js"),
        "/manifest.webmanifest" => asset!("application/manifest+json", "manifest.webmanifest"),
        "/icon.svg" => asset!("image/svg+xml", "icon.svg"),
        "/apple-touch-icon.png" => asset!("image/png", "apple-touch-icon.png"),
        "/icon-192.png" => asset!("image/png", "icon-192.png"),
        "/icon-512.png" => asset!("image/png", "icon-512.png"),
        "/js/api.js" => asset!("text/javascript; charset=utf-8", "js/api.js"),
        "/js/demo.js" => asset!("text/javascript; charset=utf-8", "js/demo.js"),
        "/js/dom.js" => asset!("text/javascript; charset=utf-8", "js/dom.js"),
        "/js/i18n.js" => asset!("text/javascript; charset=utf-8", "js/i18n.js"),
        "/js/list-live.js" => asset!("text/javascript; charset=utf-8", "js/list-live.js"),
        "/js/main.js" => asset!("text/javascript; charset=utf-8", "js/main.js"),
        "/js/model.js" => asset!("text/javascript; charset=utf-8", "js/model.js"),
        "/js/views/cards.js" => asset!("text/javascript; charset=utf-8", "js/views/cards.js"),
        "/js/views/chat.js" => asset!("text/javascript; charset=utf-8", "js/views/chat.js"),
        "/js/views/permission.js" => {
            asset!("text/javascript; charset=utf-8", "js/views/permission.js")
        }
        "/js/views/list.js" => asset!("text/javascript; charset=utf-8", "js/views/list.js"),
        "/js/views/pair.js" => asset!("text/javascript; charset=utf-8", "js/views/pair.js"),
        _ => return None,
    };
    Some(response(StatusCode::OK, mime, Bytes::from_static(bytes)))
}
