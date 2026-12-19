use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

#[test]
#[ignore = "requires the installed WebView2 Runtime and one invisible fixture window"]
fn initial_owner_dom_can_open_with_an_unfinished_image_and_refuses_a_denied_document() -> Result<()>
{
    let deny = AtomicBool::new(false);
    let reached_denied_destination = AtomicBool::new(false);
    let (pending, image) = channel();
    let respond = |mut stream: TcpStream| -> std::io::Result<()> {
        let Some(line) = fixture_request(&stream)? else {
            return Ok(());
        };
        if line.starts_with("GET /optional.png ") {
            return pending.send(stream).map_err(std::io::Error::other);
        }
        if line.starts_with("GET /forbidden ") {
            reached_denied_destination.store(true, Ordering::SeqCst);
        }
        if line.starts_with("GET / ") && deny.load(Ordering::SeqCst) {
            let port = stream.local_addr()?.port();
            return write!(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
        let body = "<!doctype html><main id='usable'>Local project</main><img src='/optional.png'><script>history.replaceState(null,'','/router?screen=2#current')</script>";
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    with_fixture("owner-dom-ready", respond, |host, udf, origin| {
        with_environment(host, udf, origin, Profile::Owner, |project, browser| {
            let second = tabs::Project {
                host: project.host,
                env: project.env,
                profile: project.profile,
                udf: project.udf,
                origin: project.origin.clone(),
            };
            let deadline = || Instant::now() + Duration::from_secs(15);
            let mut pages = tabs::TabSet::open(project, None, deadline(), || Ok(()))?;
            *browser = Some(browser_exit::Browser::pin(&pages.current().view)?);
            let result = (|| -> Result<()> {
                let held = wait(&image, deadline(), || Ok(()))?;
                let first = pages.current();
                tab_fixture_check(
                    &first.view,
                    "document.readyState === 'interactive' && location.pathname === '/router' && location.search === '?screen=2' && location.hash === '#current' && document.getElementById('usable').textContent === 'Local project'",
                )?;
                ensure!(
                    first.session.history_move.frame_revision().is_none(),
                    "early Owner open enabled capture"
                );
                tab_fixture_check(
                    &first.view,
                    "(history.replaceState(null, '', '/publish?route=3#final'), location.pathname === '/publish')",
                )?;
                pages.confirm_initial_owner(deadline(), || Ok(()))?;
                let first = pages.current();
                first.session.history_move.owner_open.published();
                deny.store(true, Ordering::SeqCst);
                let rejected = match tabs::TabSet::open(second, None, deadline(), || Ok(())) {
                    Err(error) => error,
                    Ok(mut unexpected) => {
                        unexpected.close_all()?;
                        anyhow::bail!("initial Owner open accepted a denied redirect");
                    }
                };
                ensure!(
                    rejected
                        .downcast_ref::<Refused>()
                        .is_some_and(|r| r.0 == "navigation"),
                    "{rejected:#}"
                );
                ensure!(!reached_denied_destination.load(Ordering::SeqCst));
                ensure!(
                    first
                        .session
                        .history_move
                        .observed_owner_completion
                        .get()
                        .is_none(),
                    "the held image already completed"
                );
                // SAFETY: cancel the outstanding navigation on this fixture's actual controller.
                unsafe { first.view.Stop()? };
                let until = deadline();
                while first
                    .session
                    .history_move
                    .observed_owner_completion
                    .get()
                    .is_none()
                    && Instant::now() < until
                {
                    pump(Duration::from_millis(15));
                }
                let (id, success, status) = first
                    .session
                    .history_move
                    .observed_owner_completion
                    .get()
                    .context("no native completion after Stop")?;
                eprintln!("owner fixture late completion id={id} success={success} http={status}");
                ensure!(
                    !success || !((200..300).contains(&status) || status == 304),
                    "runtime completed successfully after Stop"
                );
                ensure!(
                    pages.check_faults().is_err(),
                    "a late failure left Owner access open"
                );
                drop(held);
                Ok(())
            })();
            artifact_policy::finish(result, pages.close_all())
        })
    })
}
