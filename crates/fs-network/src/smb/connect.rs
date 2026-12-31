//! Connecting the shares CenterSearch is given and showing them below
//! [`net_dir`]. Every connection and the folder itself belong to this
//! program and end with it.

use std::fs;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::conn::PORT;
use super::fuse::Owner;
use super::ntlm::User;
use super::share::Share;
use super::tree::Tree;
use crate::open::{Folder, Problem, SignIn, list, net_dir};
use crate::{sys, system_mounts};

const CONNECT_LIMIT: Duration = Duration::from_secs(4);

/// The folder the shares are shown in, while there are any.
static TREE: Mutex<Option<Tree>> = Mutex::new(None);

fn tree() -> MutexGuard<'static, Option<Tree>> {
    TREE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A share and who signs in to it.
#[derive(Clone)]
struct Target {
    server: String,
    share: String,
    sign_in: Option<SignIn>,
}

impl Target {
    fn connect(&self) -> Result<Share, Problem> {
        let user = match &self.sign_in {
            None => None,
            Some(s) => Some(user(s).ok_or(Problem::SignIn)?),
        };
        let address = find(&self.server)?;
        let share = Share::connect(address, &self.server, &self.share, user.as_ref());
        share.map_err(|e| match Problem::of(&e) {
            // Not open to everybody: it wants a username and password.
            Problem::Denied if user.is_none() => Problem::SignIn,
            why => why,
        })
    }
}

/// `None` when nobody can be called that.
fn user(s: &SignIn) -> Option<User<'_>> {
    let (domain, name) = s.user.split_once('\\').unwrap_or(("", &s.user));
    let plain = |t: &str| !t.chars().any(char::is_control);
    let fits = !name.is_empty() && plain(name) && plain(domain);
    (fits && s.user.len() + s.password.len() < 4096).then_some(User {
        name,
        domain,
        password: &s.password,
    })
}

pub(crate) fn open_share(
    folder: &Folder,
    sign_in: Option<&SignIn>,
    again: bool,
    given_up: &AtomicBool,
) -> Result<bool, Problem> {
    let point = &folder.path;
    let top = net_dir();
    let place = point.strip_prefix(&top).ok_or(Problem::NoFolder)?;
    let place = place.trim_start_matches('/');
    if !again && let Some(known) = as_it_is(&top, place) {
        return known;
    }
    let mut parts = folder.share.trim_start_matches('\\').splitn(3, '\\');
    let mut part = || parts.next().unwrap_or_default().to_owned();
    let target = Target {
        server: part(),
        share: part(),
        sign_in: sign_in.cloned(),
    };
    let inner = part();
    let mut share = target.connect()?;
    let opened = share.open(&inner, Some(true));
    let (id, _) = opened.map_err(|e| Problem::of(&e))?;
    share.close(&id).map_err(|e| Problem::of(&e))?;
    // Nobody waits any more: nothing is shown that nobody would close.
    let mut tree = tree();
    if given_up.load(Ordering::SeqCst) {
        return Err(Problem::NoAnswer);
    }
    let connect = Box::new(move || {
        let share = target.connect();
        share.map_err(|p| io::Error::from_raw_os_error(p.errno()))
    });
    shown(&mut tree, &top)
        .and_then(|tree| tree.add(place, share, connect))
        .map_err(|e| Problem::of(&e))?;
    drop(tree);
    list(point).map(|()| true)
}

/// The answer for a folder that needs no new connection: it is connected,
/// itself or as part of a larger share that answers.
fn as_it_is(top: &str, place: &str) -> Option<Result<bool, Problem>> {
    let over = tree().as_ref()?.place_of(place)?;
    match list(&format!("{top}/{place}")) {
        Ok(()) => Some(Ok(false)),
        // The larger share is not given up for a folder it does not show.
        Err(p) if over != place && list(&format!("{top}/{over}")).is_ok() => Some(Err(p)),
        Err(_) => None,
    }
}

fn is_mounted(top: &str) -> bool {
    system_mounts().iter().any(|m| m.point == top)
}

/// The folder of the shares, mounted now if it is not.
fn shown<'a>(tree: &'a mut Option<Tree>, top: &str) -> io::Result<&'a Tree> {
    if tree.is_some() && !is_mounted(top) {
        *tree = None;
    }
    if tree.is_none() {
        // One that a program which ended suddenly left behind.
        if is_mounted(top) {
            sys::unmount(Path::new(top));
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(top)?;
        let device = sys::mount(Path::new(top))?;
        let (user, group) = sys::this_user();
        let owner = Owner {
            user,
            group,
            all_read: false,
        };
        *tree = Some(Tree::start(device, owner)?);
    }
    tree.as_ref().ok_or_else(|| io::ErrorKind::NotFound.into())
}

/// Ends the connections of the folders `keep` does not name.
pub(crate) fn close_others(keep: &[String]) {
    let mut tree = tree();
    let Some(open) = tree.as_ref() else {
        return;
    };
    let top = net_dir();
    let kept = |place: &str| keep.iter().any(|k| *k == format!("{top}/{place}"));
    if !open.close_others(kept) {
        sys::unmount(Path::new(&top));
        let _ = fs::remove_dir(&top);
        *tree = None;
    }
}

/// The server's address, once it answers there. An IPv6 address of the own
/// network leads to it only with the network card it belongs to, which stays
/// in it.
fn find(server: &str) -> Result<SocketAddr, Problem> {
    find_at(server, PORT)
}

fn find_at(server: &str, port: u16) -> Result<SocketAddr, Problem> {
    // A bare name may be known only by its mDNS name.
    let names = [server.to_owned(), format!("{server}.local")];
    let addresses: Vec<SocketAddr> = names
        .iter()
        .find_map(|name| {
            let found: Vec<_> = (name.as_str(), port).to_socket_addrs().ok()?.collect();
            (!found.is_empty()).then_some(found)
        })
        .ok_or(Problem::NoServer)?;
    let mut why = Problem::NoServer;
    for address in addresses.iter().take(3) {
        match TcpStream::connect_timeout(address, CONNECT_LIMIT) {
            Ok(_) => return Ok(*address),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {}
            Err(_) => why = Problem::NoAnswer,
        }
    }
    Err(why)
}

#[cfg(test)]
mod tests {
    use std::net::{Shutdown, SocketAddrV6, TcpListener};
    use std::thread;

    use zeroize::Zeroizing;

    use super::*;

    #[test]
    fn a_user_can_be_named_with_a_domain() {
        let of = |name: &str| {
            let s = SignIn {
                user: name.into(),
                password: Zeroizing::new("x".into()),
            };
            user(&s).map(|u| (u.domain.to_owned(), u.name.to_owned()))
        };
        let pair = |d: &str, n: &str| Some((d.to_owned(), n.to_owned()));
        assert_eq!(of("anna"), pair("", "anna"));
        assert_eq!(of(r"HOME\anna"), pair("HOME", "anna"));
        assert_eq!(of("anna@home.example"), pair("", "anna@home.example"));
        assert_eq!(of("a\nb"), None);
        assert_eq!(of(""), None);
        assert_eq!(of(r"HOME\"), None);
    }

    #[test]
    fn a_server_that_is_not_there_is_told() {
        assert_eq!(find("cs-nowhere.invalid"), Err(Problem::NoServer));
    }

    /// This computer's own addresses of the own network, each with the number
    /// and the name of its card.
    fn own_network_addresses() -> Vec<(std::net::Ipv6Addr, u32, String)> {
        let table = fs::read_to_string("/proc/net/if_inet6").unwrap();
        let address = |line: &str| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let &[address, card, _, scope, _, name] = fields.as_slice() else {
                return None;
            };
            let address = u128::from_str_radix(address, 16).ok()?;
            let card = u32::from_str_radix(card, 16).ok()?;
            (scope == "20").then(|| (address.into(), card, name.to_owned()))
        };
        table.lines().filter_map(address).collect()
    }

    /// Listens at this address and passes every connection on to the VM's
    /// Samba, which itself listens at its IPv4 address only. Gives the port.
    fn samba_at(address: SocketAddrV6) -> u16 {
        let listener = TcpListener::bind(address).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for here in listener.incoming() {
                let here = here.unwrap();
                let samba = TcpStream::connect(("192.168.77.1", PORT)).unwrap();
                let ways = [
                    (here.try_clone().unwrap(), samba.try_clone().unwrap()),
                    (samba, here),
                ];
                for (mut from, mut to) in ways {
                    thread::spawn(move || {
                        let _ = io::copy(&mut from, &mut to);
                        let _ = to.shutdown(Shutdown::Write);
                    });
                }
            }
        });
        port
    }

    #[test]
    #[ignore = "Linux test VM only, with the Samba share"]
    fn an_address_of_the_own_network_is_reached_by_its_card() {
        let password = fs::read_to_string("/home/tester/samba-password.txt").unwrap();
        let user = User {
            name: "csshare",
            domain: "",
            password: password.trim(),
        };
        let own = own_network_addresses();
        assert!(!own.is_empty(), "no card has an address of the own network");
        for (address, card, name) in own {
            let port = samba_at(SocketAddrV6::new(address, 0, 0, card));
            let server = format!("{address}%{name}");
            let found = find_at(&server, port).unwrap();
            let expected = SocketAddrV6::new(address, port, 0, card);
            assert_eq!(found, SocketAddr::V6(expected));
            assert!(find_at(&address.to_string(), port).is_err(), "no card");

            let mut share = Share::connect(found, &server, "cs-share", Some(&user)).unwrap();
            let listed = share.list("").unwrap();
            assert!(!listed.is_empty(), "the share is listed");
        }
    }
}
