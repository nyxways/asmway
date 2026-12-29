//! The debug information that is not beside its program, from symbol servers: PDB files, such as Microsoft's for the files of
//! Windows, and the files of debuginfod for stripped ELF files, such as the libraries of a Linux system. For what
//! debuginfod does not have of Ubuntu, the package with the debug files of the distribution.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, fs, process};

use asmway_core::load::{DebugId, debug_id, load};

use crate::args::Args;
use crate::files::unread;

const MICROSOFT: &str = "https://msdl.microsoft.com/download/symbols";
/// Asks the servers of the distributions.
const ELFUTILS: &str = "https://debuginfod.elfutils.org";
/// Has each file of a package of Ubuntu under its name, also over HTTPS, which the server of the debug packages has
/// not.
const LAUNCHPAD: &str = "https://launchpad.net/ubuntu/+archive/primary/+files";

/// Where debuggers look for symbols.
#[derive(Debug, Default, PartialEq, Eq)]
struct Places {
    folders: Vec<PathBuf>,
    servers: Vec<String>,
}

impl Places {
    /// Of a text such as `srv*C:\\Symbols*https://example.com/symbols;D:\\pdb`.
    fn of_text(text: &str) -> Self {
        let mut places = Self::default();
        for place in text.split([';', '*']).map(str::trim) {
            let small = place.to_ascii_lowercase();
            if matches!(small.as_str(), "" | "srv" | "symsrv" | "symsrv.dll" | "cache") {
                continue;
            }
            if small.starts_with("https://") || small.starts_with("http://") {
                places.servers.push(place.trim_end_matches('/').to_owned());
            } else {
                places.folders.push(PathBuf::from(place));
            }
        }
        places
    }

    fn of_system() -> Self {
        let mut places = Self::of_text(&env::var("_NT_SYMBOL_PATH").unwrap_or_default());
        places.folders.extend(own_folder());
        // Where WinDbg keeps them unless told otherwise.
        places.folders.extend(folder_in("ProgramData").map(|folder| folder.join("dbg").join("sym")));
        if places.servers.is_empty() {
            places.servers.push(MICROSOFT.to_owned());
        }
        places
    }

    /// Where debuggers look for the debug files of ELF files. `servers` is the text of `DEBUGINFOD_URLS`.
    fn of_elf(servers: &str, cache: Option<PathBuf>) -> Self {
        let is_server = |place: &&str| place.starts_with("https://") || place.starts_with("http://");
        let mut servers: Vec<String> =
            servers.split_whitespace().filter(is_server).map(|place| place.trim_end_matches('/').to_owned()).collect();
        if servers.is_empty() {
            servers.push(ELFUTILS.to_owned());
        }
        Self { folders: own_folder().into_iter().chain(cache).collect(), servers }
    }

    fn of(id: &DebugId) -> Self {
        if !id.of_elf {
            return Self::of_system();
        }
        let cache = folder_in("DEBUGINFOD_CACHE_PATH").or_else(|| {
            let caches = folder_in("XDG_CACHE_HOME").or_else(|| folder_in("HOME").map(|home| home.join(".cache")));
            caches.map(|caches| caches.join("debuginfod_client"))
        });
        Self::of_elf(&env::var("DEBUGINFOD_URLS").unwrap_or_default(), cache)
    }

    /// The files that can be the debug information, which may be of another build.
    fn files(&self, id: &DebugId) -> Vec<PathBuf> {
        let of_folder = |folder: &PathBuf| {
            if id.of_elf {
                // As asmway keeps them, and as the client of debuginfod does.
                [folder.join(&id.name).join(&id.key).join(&id.name), folder.join(&id.key).join(&id.name)]
            } else {
                [folder.join(&id.name).join(&id.key).join(&id.name), folder.join(&id.name)]
            }
        };
        let installed = id.of_elf.then(|| installed(&id.key)).flatten();
        // Those that came with a package, which has more than what was asked for.
        let packaged = self.folders.iter().filter_map(|folder| by_build(&folder.join(".build-id"), &id.key));
        let packaged = packaged.filter(|_| id.of_elf);
        let found = installed.into_iter().chain(self.folders.iter().flat_map(of_folder)).chain(packaged);
        found.filter(|path| path.is_file()).collect()
    }
}

/// Where the packages of a distribution put the debug file of a build.
fn installed(key: &str) -> Option<PathBuf> {
    by_build(Path::new("/usr/lib/debug/.build-id"), key)
}

/// The place of the debug file of a build under a folder that has them by build id.
fn by_build(folder: &Path, key: &str) -> Option<PathBuf> {
    let (first, rest) = key.split_at_checked(2)?;
    Some(folder.join(first).join(format!("{rest}.debug")))
}

fn folder_in(variable: &str) -> Option<PathBuf> {
    env::var_os(variable).map(PathBuf::from).filter(|folder| folder.is_absolute())
}

/// Where asmway keeps what it got.
fn own_folder() -> Option<PathBuf> {
    let caches = if cfg!(windows) {
        folder_in("LOCALAPPDATA")
    } else {
        folder_in("XDG_CACHE_HOME").or_else(|| folder_in("HOME").map(|home| home.join(".cache")))
    };
    caches.map(|caches| caches.join("asmway").join("symbols"))
}

/// The files on this machine that can be the debug information of a program, which may be of another build.
pub(crate) fn candidates(file: &[u8]) -> Vec<PathBuf> {
    debug_id(file).map(|id| Places::of(&id).files(&id)).unwrap_or_default()
}

/// Whether Microsoft may have the PDB of the file.
pub(crate) fn is_of_windows(path: &Path) -> bool {
    let small = |path: &Path| PathBuf::from(path.to_string_lossy().to_ascii_lowercase());
    folder_in("SystemRoot").is_some_and(|windows| small(path).starts_with(small(&windows)))
}

/// Whether the file is of an installation of .NET, which Microsoft may have the debug file of.
pub(crate) fn is_of_dotnet(path: &Path) -> bool {
    path.components().any(|part| {
        let part = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        part == "dotnet" || part.starts_with("microsoft.netcore.app")
    })
}

/// Gets the debug information of a program from a symbol server, unless it is here.
pub(crate) fn symbols(args: &Args) -> Result<String, String> {
    let [path] = args.plain.as_slice() else { return Err(args.needs("a file")) };
    let file = fs::read(path).map_err(|e| unread(Path::new(path), &e))?;
    let id = debug_id(&file).ok_or_else(|| format!("{path}: names no PDB and has no build id"))?;
    let mut places = Places::of(&id);
    if id.of_elf && is_of_dotnet(&fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))) {
        places.servers.push(MICROSOFT.to_owned());
    }
    let fits = |path: &PathBuf| fs::read(path).is_ok_and(|debug| load(&file, Some(&debug)).is_ok());
    let found = match places.files(&id).into_iter().find(fits) {
        Some(found) => found,
        None => {
            let folder = own_folder().ok_or("there is no folder to keep it in: set HOME")?;
            get(&file, &id, &places.servers, &folder).or_else(|error| {
                match from_package(Path::new(path), &id, &folder) {
                    Some(Ok(found)) if fits(&found) => Ok(found),
                    Some(Ok(_)) => Err(format!("{error}\nnor does its debug package")),
                    Some(Err(more)) => Err(format!("{error}\n{more}")),
                    None => Err(error),
                }
            })?
        }
    };
    Ok(format!("{}\n", found.display()))
}

/// From the first server that has it.
fn get(file: &[u8], id: &DebugId, servers: &[String], folder: &Path) -> Result<PathBuf, String> {
    let of_name = folder.join(&id.name);
    let of_build = of_name.join(&id.key);
    fs::create_dir_all(&of_build).map_err(|e| unread(&of_build, &e))?;
    let whole = of_build.join(&id.name);
    // Another asmway never sees a half of it.
    let part = of_build.join(format!("{}.part", process::id()));
    let mut errors = Vec::new();
    for server in servers {
        let got = fetch(server, id, &part).and_then(|()| {
            let debug = fs::read(&part).map_err(|e| unread(&part, &e))?;
            load(file, Some(&debug)).map_err(|_| format!("{server}: gave a damaged {}", id.name))?;
            fs::rename(&part, &whole).map_err(|e| unread(&whole, &e))
        });
        match got {
            Ok(()) => return Ok(whole),
            Err(error) => errors.push(error),
        }
        // It is not there when nothing came.
        let _ = fs::remove_file(&part);
    }
    // Only when they are empty.
    let _ = fs::remove_dir(&of_build).and_then(|()| fs::remove_dir(&of_name));
    Err(errors.join("\n"))
}

/// The name of the file of the debug package of a package of Ubuntu. `found` is what `dpkg-query` says of it: its
/// version and architecture, each on a line.
fn debug_package(package: &str, found: &str) -> Option<String> {
    let mut lines = found.lines();
    let (version, arch) = (lines.next()?, lines.next()?);
    // A number before `:` is not in the names of files.
    let version = version.split_once(':').map_or(version, |(_, rest)| rest);
    Some(format!("{package}-dbgsym_{version}_{arch}.ddeb"))
}

/// What a command printed, when it succeeded.
fn printed(command: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(command).args(args).output().ok().filter(|output| output.status.success())?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The debug file from the debug package of the Ubuntu package that `path` is of, which is downloaded and unpacked
/// into `folder` without installing it. `None` where there is no such package.
fn from_package(path: &Path, id: &DebugId, folder: &Path) -> Option<Result<PathBuf, String>> {
    let release = fs::read_to_string("/etc/os-release").ok()?;
    if !id.of_elf || !release.lines().any(|line| line == "ID=ubuntu") {
        return None;
    }
    let real = fs::canonicalize(path).ok()?;
    let owner = printed("dpkg-query", &["--search", real.to_str()?])?;
    // `name:arch: /the/file`, where the architecture can be left out.
    let (owner, _) = owner.lines().next()?.split_once(": ")?;
    let found = printed("dpkg-query", &["--show", "--showformat=${Version}\\n${Architecture}", owner])?;
    let name = debug_package(owner.split(':').next()?, &found)?;
    Some(unpack(&name, folder).and_then(|()| {
        by_build(&folder.join(".build-id"), &id.key)
            .filter(|found| found.is_file())
            .ok_or_else(|| format!("{name}: has no debug file of this build"))
    }))
}

/// Downloads a debug package and keeps the debug files that it has, by their build ids.
fn unpack(name: &str, folder: &Path) -> Result<(), String> {
    let work = folder.join(format!("package.{}", process::id()));
    let tree = work.join("tree");
    fs::create_dir_all(&tree).map_err(|e| unread(&tree, &e))?;
    let done = (|| {
        eprintln!("getting {name} from launchpad.net");
        let package = work.join(name);
        download(LAUNCHPAD, &format!("{LAUNCHPAD}/{name}"), name, &package)?;
        let failed = |e: std::io::Error| format!("{name}: could not unpack it: {e}");
        let mut files = Command::new("dpkg-deb")
            .arg("--fsys-tarfile")
            .arg(&package)
            .stdout(Stdio::piped())
            .spawn()
            .map_err(failed)?;
        let input = files.stdout.take().map_or_else(Stdio::null, Stdio::from);
        // `tar` leaves out names that would lead out of the folder.
        let unpacked = Command::new("tar").arg("-x").arg("-C").arg(&tree).stdin(input).status().map_err(failed)?;
        if !files.wait().map_err(failed)?.success() || !unpacked.success() {
            return Err(format!("{name}: could not unpack it"));
        }
        keep(&tree.join("usr/lib/debug/.build-id"), &folder.join(".build-id")).map_err(failed)
    })();
    // What is left behind is in our own folder.
    let _ = fs::remove_dir_all(&work);
    done
}

/// Moves the debug files of one folder by build id into another.
fn keep(from: &Path, to: &Path) -> std::io::Result<()> {
    for first in fs::read_dir(from)? {
        let first = first?;
        let into = to.join(first.file_name());
        fs::create_dir_all(&into)?;
        for file in fs::read_dir(first.path())? {
            let file = file?;
            if file.file_type()?.is_file() {
                fs::rename(file.path(), into.join(file.file_name()))?;
            }
        }
    }
    Ok(())
}

fn fetch(server: &str, id: &DebugId, to: &Path) -> Result<(), String> {
    let DebugId { name, key, .. } = id;
    let address = match (id.of_elf, server == MICROSOFT) {
        // Microsoft has those of .NET as its debuggers name them.
        (true, true) => format!("{server}/_.debug/elf-buildid-sym-{key}/_.debug"),
        (true, false) => format!("{server}/buildid/{key}/{name}"),
        (false, _) => format!("{server}/{name}/{key}/{name}"),
    };
    download(server, &address, &format!("{name} of this build"), to)
}

/// With `curl`, which Windows has, so that asmway itself has no code that speaks to a network.
fn download(server: &str, address: &str, what: &str, to: &Path) -> Result<(), String> {
    let of_windows = folder_in("SystemRoot").map(|windows| windows.join("System32").join("curl.exe"));
    let curl = of_windows.filter(|curl| curl.is_file()).unwrap_or_else(|| PathBuf::from("curl"));
    // A server that is asked safely may not send the request on to one that is not.
    let protocols = if server.to_ascii_lowercase().starts_with("https:") { "=https" } else { "=http,https" };
    let mut command = Command::new(curl);
    command.args(["--fail", "--location", "--silent", "--show-error", "--connect-timeout", "30", "--proto", protocols]);
    command.arg("--output").arg(to).arg(address);
    let output = command.output().map_err(|e| match e.kind() {
        ErrorKind::NotFound => "this needs curl, which is not installed".to_owned(),
        _ => format!("curl: {e}"),
    })?;
    match output.status.code() {
        Some(0) => Ok(()),
        // The server answered with an error.
        Some(22) => Err(format!("{server}: does not have {what}")),
        _ => Err(format!("{server}: {}", String::from_utf8_lossy(&output.stderr).trim())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_places_of_debuggers() {
        let places = |folders: &[&str], servers: &[&str]| Places {
            folders: folders.iter().map(PathBuf::from).collect(),
            servers: servers.iter().map(|&server| server.to_owned()).collect(),
        };
        assert_eq!(
            Places::of_text(
                "SRV*C:\\Symbols*https://one.example/symbols/; D:\\pdb;cache*E:\\cache;srv*http://two.example"
            ),
            places(&["C:\\Symbols", "D:\\pdb", "E:\\cache"], &["https://one.example/symbols", "http://two.example"])
        );
        assert_eq!(Places::of_text("symsrv*symsrv.dll*\\\\server\\share"), places(&["\\\\server\\share"], &[]));
        assert_eq!(Places::of_text(""), Places::default());
    }

    #[test]
    fn the_names_of_debug_packages() {
        let name = debug_package("dotnet-runtime-8.0", "8.0.34-0ubuntu1~24.04.1\namd64");
        assert_eq!(name.as_deref(), Some("dotnet-runtime-8.0-dbgsym_8.0.34-0ubuntu1~24.04.1_amd64.ddeb"));
        let name = debug_package("tar", "1:1.35-3\namd64");
        assert_eq!(name.as_deref(), Some("tar-dbgsym_1.35-3_amd64.ddeb"));
        assert_eq!(debug_package("tar", "1.35"), None);
        assert!(is_of_dotnet(Path::new("/usr/lib/dotnet/shared/Microsoft.NETCore.App/8.0.34/libclrjit.so")));
        assert!(is_of_dotnet(Path::new(
            "/home/u/.nuget/packages/microsoft.netcore.app.runtime.linux-x64/libcoreclr.so"
        )));
        assert!(!is_of_dotnet(Path::new("/usr/lib/x86_64-linux-gnu/libc.so.6")));
    }

    #[test]
    fn the_places_of_debug_files() {
        let places =
            Places::of_elf(" https://one.example/ ima:enforcing http://two.example ", Some(PathBuf::from("cache")));
        assert_eq!(places.servers, ["https://one.example", "http://two.example"]);
        assert_eq!(places.folders.last(), Some(&PathBuf::from("cache")));
        assert_eq!(Places::of_elf("", None).servers, [ELFUTILS]);
        assert_eq!(installed("abcdef"), Some(Path::new("/usr/lib/debug/.build-id/ab/cdef.debug").to_owned()));
        assert_eq!(installed(""), None);
    }

    #[cfg(windows)]
    #[test]
    fn files_of_windows() {
        let windows = env::var("SystemRoot").unwrap();
        assert!(is_of_windows(Path::new(&format!("{}/SYSTEM32/ntdll.dll", windows.to_uppercase()))));
        assert!(!is_of_windows(Path::new(&format!("{windows}.old/ntdll.dll"))));
        assert!(!is_of_windows(Path::new("ntdll.dll")));
    }

    /// Answers requests until one has what it asks for, and gives how many there were.
    #[cfg(windows)]
    fn serve(listener: &std::net::TcpListener, path: &str, content: &[u8]) -> usize {
        use std::io::{BufRead as _, BufReader, Write as _};

        for (count, stream) in (1..).zip(listener.incoming()) {
            let mut stream = stream.unwrap();
            let request: Vec<String> =
                BufReader::new(&stream).lines().map(Result::unwrap).take_while(|line| !line.is_empty()).collect();
            let found = request[0] == format!("GET {path} HTTP/1.1");
            let (status, body) = if found { ("200 OK", content) } else { ("404 Not Found", &b"no"[..]) };
            write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            stream.write_all(body).unwrap();
            if found {
                return count;
            }
        }
        0
    }

    #[cfg(windows)]
    #[test]
    fn the_pdb_of_this_test_from_a_server() {
        let program = env::current_exe().unwrap();
        let file = fs::read(&program).unwrap();
        let id = debug_id(&file).unwrap();
        let debug = fs::read(program.with_file_name(&id.name)).unwrap();
        let folder = env::temp_dir().join(format!("asmway-symbols-{}", process::id()));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let servers = [format!("{server}/empty"), format!("{server}/full")];
        let path = format!("/full/{0}/{1}/{0}", id.name, id.key);
        let got = std::thread::scope(|scope| {
            let asked = scope.spawn(|| serve(&listener, &path, &debug));
            let got = get(&file, &id, &servers, &folder).unwrap();
            assert_eq!(asked.join().unwrap(), 2);
            got
        });
        assert!(fs::read(&got).unwrap() == debug);
        let places = Places { folders: vec![folder.clone()], servers: Vec::new() };
        assert_eq!(places.files(&id), [got]);
        assert_eq!(fs::read_dir(folder.join(&id.name).join(&id.key)).unwrap().count(), 1);

        // One that has it not, and one that gives something else, leave nothing behind.
        let other = DebugId { key: "0".to_owned(), name: "other.pdb".to_owned(), of_elf: false };
        let error = std::thread::scope(|scope| {
            scope.spawn(|| serve(&listener, "/full/other.pdb/0/other.pdb", b"no PDB"));
            get(&file, &other, &servers, &folder).unwrap_err()
        });
        assert_eq!(
            error,
            format!("{server}/empty: does not have other.pdb of this build\n{server}/full: gave a damaged other.pdb")
        );
        assert!(!folder.join("other.pdb").exists());
        fs::remove_dir_all(&folder).unwrap();
    }
}
