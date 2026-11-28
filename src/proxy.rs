use crate::policy::{Store, domain, matched};
use anyhow::{Context, Result, ensure};
use http_body_util::{BodyExt, Full, combinators::UnsyncBoxBody};
use hyper::{
    Method, Request, Response, StatusCode, Uri,
    body::{Bytes, Incoming},
    header::{CONNECTION, HOST, HeaderMap, HeaderValue},
    http::uri::Authority,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use std::{convert::Infallible, net::SocketAddrV4, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, watch},
    time::timeout,
};

type Body = UnsyncBoxBody<Bytes, hyper::Error>;
const DIAL: Duration = Duration::from_secs(8);
fn reply(code: StatusCode, tag: &'static str) -> Response<Body> {
    let mut res = Response::new(
        Full::new(if tag == "blocked" {
            Bytes::from_static(b"Blocked by veto")
        } else {
            Bytes::new()
        })
        .map_err(|never| match never {})
        .boxed_unsync(),
    );
    *res.status_mut() = code;
    if tag == "blocked" {
        res.headers_mut().insert(
            "content-type",
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
    }
    res.headers_mut()
        .insert("x-veto-result", HeaderValue::from_static(tag));
    res
}

fn strip_hop(headers: &mut HeaderMap) {
    let names: Vec<_> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .filter_map(|s| hyper::header::HeaderName::from_bytes(s.trim().as_bytes()).ok())
        .collect();
    for name in names {
        headers.remove(name);
    }
    for name in [
        "connection",
        "proxy-connection",
        "keep-alive",
        "proxy-authorization",
        "proxy-authenticate",
        "upgrade",
        "te",
        "trailer",
        "transfer-encoding",
        "x-veto-result",
    ] {
        headers.remove(name);
    }
}

fn target(req: &Request<Incoming>) -> Result<(String, u16, Authority)> {
    let uri = req.uri();
    let tunnel = req.method() == Method::CONNECT;
    ensure!(
        if tunnel {
            uri.scheme().is_none() && uri.path_and_query().is_none()
        } else {
            uri.scheme_str() == Some("http")
        },
        "invalid proxy request"
    );
    let authority = uri.authority().context("missing authority")?.clone();
    ensure!(!authority.as_str().contains('@'), "userinfo in destination");
    let host = domain(authority.host())?;
    let port = match authority.as_str().split_once(':') {
        Some((_, p)) => p.parse::<u16>()?,
        None if !tunnel => 80,
        None => anyhow::bail!("missing CONNECT port"),
    };
    ensure!(port != 0, "invalid port");
    Ok((host, port, authority))
}

async fn handle(
    mut req: Request<Incoming>,
    store: Store,
    mut revision: watch::Receiver<Option<std::collections::BTreeSet<String>>>,
    addr: SocketAddrV4,
    slots: Arc<tokio::sync::OwnedSemaphorePermit>,
) -> Response<Body> {
    if req.method() == Method::OPTIONS && req.uri() == "*" {
        return reply(StatusCode::NO_CONTENT, "ready");
    }
    let Ok((host, port, authority)) = target(&req) else {
        return reply(StatusCode::BAD_REQUEST, "invalid-target");
    };
    match store.read() {
        Ok(rules) if matched(&rules, &host).is_some() => {
            return reply(StatusCode::FORBIDDEN, "blocked");
        }
        Err(_) => return reply(StatusCode::SERVICE_UNAVAILABLE, "rules-unavailable"),
        _ => {}
    }
    // Resolve once and dial the checked address, including when a hostname aliases the proxy itself.
    let dial = async {
        let peers: Vec<_> = tokio::net::lookup_host((host.as_str(), port))
            .await?
            .filter(|p| !(p.ip().is_loopback() && p.port() == addr.port()))
            .collect();
        TcpStream::connect(peers.as_slice()).await
    };
    let Ok(Ok(socket)) = timeout(DIAL, dial).await else {
        return reply(StatusCode::BAD_GATEWAY, "upstream-unavailable");
    };
    if req.method() == Method::CONNECT {
        let upgrade = hyper::upgrade::on(&mut req);
        tokio::spawn(async move {
            let _permit = slots;
            if let Ok(upgraded) = upgrade.await {
                let mut client = TokioIo::new(upgraded);
                let mut server = socket;
                let revoked = async {
                    loop {
                        revision.borrow_and_update();
                        if store
                            .read()
                            .ok()
                            .is_none_or(|rules| matched(&rules, &host).is_some())
                        {
                            break;
                        }
                        if revision.changed().await.is_err() {
                            break;
                        }
                    }
                };
                tokio::select! { _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {}, _ = revoked => {} }
            }
        });
        return reply(StatusCode::OK, "connected");
    }
    strip_hop(req.headers_mut());
    req.headers_mut().insert(
        HOST,
        HeaderValue::from_str(authority.as_str()).expect("validated authority"),
    );
    *req.uri_mut() = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/")
        .parse::<Uri>()
        .expect("validated path");
    let Ok((mut tx, conn)) = hyper::client::conn::http1::handshake(TokioIo::new(socket)).await
    else {
        return reply(StatusCode::BAD_GATEWAY, "upstream-unavailable");
    };
    tokio::spawn(conn);
    match timeout(Duration::from_secs(30), tx.send_request(req)).await {
        Ok(Ok(mut res)) => {
            strip_hop(res.headers_mut());
            res.map(BodyExt::boxed_unsync)
        }
        _ => reply(StatusCode::BAD_GATEWAY, "upstream-unavailable"),
    }
}

pub async fn serve_bound(listener: TcpListener, addr: SocketAddrV4, store: Store) -> Result<()> {
    let (tx, rx) = watch::channel(Some(store.read()?));
    let watcher = store.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let next = watcher.read().ok();
            tx.send_if_modified(|prev| {
                if *prev == next {
                    false
                } else {
                    *prev = next;
                    true
                }
            });
        }
    });
    eprintln!("veto proxy listening on {addr}");
    let limit = Arc::new(Semaphore::new(256));
    loop {
        let slot = Arc::new(limit.clone().acquire_owned().await?);
        let (stream, _) = listener.accept().await?;
        let store = store.clone();
        let rx = rx.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req| {
                let fut = handle(req, store.clone(), rx.clone(), addr, slot.clone());
                async move { Ok::<_, Infallible>(fut.await) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}
