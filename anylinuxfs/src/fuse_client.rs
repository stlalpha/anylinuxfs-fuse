use anyhow::{Context, Result};
use common_utils::fuse_protocol::{FileType, Operation, Request, Response, ResponseData};
use fuser::{
    FileAttr as FuserFileAttr, FileType as FuserFileType, Filesystem, ReplyAttr, ReplyData,
    ReplyDirectory, ReplyEntry, ReplyOpen, Request as FuserRequest,
};
use std::ffi::OsStr;
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// FUSE filesystem client that communicates with the VM via vsock
pub struct VsockFuseClient {
    stream: Arc<Mutex<UnixStream>>,
    reader: Arc<Mutex<BufReader<UnixStream>>>,
    next_request_id: AtomicU64,
}

impl VsockFuseClient {
    /// Create a new FUSE client connected to the VM
    pub fn new(vsock_path: &Path) -> Result<Self> {
        let stream = UnixStream::connect(vsock_path)
            .context(format!("Failed to connect to vsock at {}", vsock_path.display()))?;

        let reader_stream = stream.try_clone()?;

        Ok(Self {
            stream: Arc::new(Mutex::new(stream)),
            reader: Arc::new(Mutex::new(BufReader::new(reader_stream))),
            next_request_id: AtomicU64::new(1),
        })
    }

    /// Send a request and wait for response
    fn send_request(&self, op: Operation) -> Result<ResponseData> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::SeqCst);
        let request = Request::new(request_id, op);

        // Send request
        {
            let mut stream = self.stream.lock().unwrap();
            request.write_to(&mut *stream)
                .context("Failed to send request")?;
        }

        // Read response
        let response = {
            let mut reader = self.reader.lock().unwrap();
            Response::read_from(&mut *reader)
                .context("Failed to read response")?
        };

        // Verify response ID matches
        if response.id != request_id {
            anyhow::bail!("Response ID mismatch: expected {}, got {}", request_id, response.id);
        }

        // Return result
        match response.result {
            Ok(data) => Ok(data),
            Err(errno) => Err(anyhow::anyhow!("Operation failed with errno: {}", errno)),
        }
    }

    /// Convert our FileAttr to fuser::FileAttr
    fn convert_attr(attr: &common_utils::fuse_protocol::FileAttr) -> FuserFileAttr {
        let kind = if attr.mode & libc::S_IFMT == libc::S_IFDIR {
            FuserFileType::Directory
        } else if attr.mode & libc::S_IFMT == libc::S_IFLNK {
            FuserFileType::Symlink
        } else if attr.mode & libc::S_IFMT == libc::S_IFBLK {
            FuserFileType::BlockDevice
        } else if attr.mode & libc::S_IFMT == libc::S_IFCHR {
            FuserFileType::CharDevice
        } else if attr.mode & libc::S_IFMT == libc::S_IFIFO {
            FuserFileType::NamedPipe
        } else if attr.mode & libc::S_IFMT == libc::S_IFSOCK {
            FuserFileType::Socket
        } else {
            FuserFileType::RegularFile
        };

        FuserFileAttr {
            ino: attr.ino,
            size: attr.size,
            blocks: attr.blocks,
            atime: UNIX_EPOCH + Duration::from_secs(attr.atime as u64),
            mtime: UNIX_EPOCH + Duration::from_secs(attr.mtime as u64),
            ctime: UNIX_EPOCH + Duration::from_secs(attr.ctime as u64),
            crtime: UNIX_EPOCH,
            kind,
            perm: (attr.mode & 0o7777) as u16,
            nlink: attr.nlink,
            uid: attr.uid,
            gid: attr.gid,
            rdev: attr.rdev,
            blksize: attr.blksize,
            flags: 0,
        }
    }

    /// Convert our FileType to fuser::FileType
    fn convert_file_type(ft: &FileType) -> FuserFileType {
        match ft {
            FileType::RegularFile => FuserFileType::RegularFile,
            FileType::Directory => FuserFileType::Directory,
            FileType::Symlink => FuserFileType::Symlink,
            FileType::BlockDevice => FuserFileType::BlockDevice,
            FileType::CharDevice => FuserFileType::CharDevice,
            FileType::NamedPipe => FuserFileType::NamedPipe,
            FileType::Socket => FuserFileType::Socket,
        }
    }
}

impl Filesystem for VsockFuseClient {
    fn lookup(&mut self, _req: &FuserRequest, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let name_str = match name.to_str() {
            Some(s) => s.to_string(),
            None => {
                reply.error(libc::EINVAL);
                return;
            }
        };

        match self.send_request(Operation::Lookup { parent, name: name_str }) {
            Ok(ResponseData::Attr(attr)) => {
                let fuser_attr = Self::convert_attr(&attr);
                reply.entry(&Duration::from_secs(1), &fuser_attr, 0);
            }
            Ok(_) => reply.error(libc::EIO),
            Err(e) => {
                eprintln!("lookup error: {:#}", e);
                reply.error(libc::ENOENT);
            }
        }
    }

    fn getattr(&mut self, _req: &FuserRequest, ino: u64, reply: ReplyAttr) {
        match self.send_request(Operation::GetAttr { ino }) {
            Ok(ResponseData::Attr(attr)) => {
                let fuser_attr = Self::convert_attr(&attr);
                reply.attr(&Duration::from_secs(1), &fuser_attr);
            }
            Ok(_) => reply.error(libc::EIO),
            Err(e) => {
                eprintln!("getattr error: {:#}", e);
                reply.error(libc::ENOENT);
            }
        }
    }

    fn readdir(
        &mut self,
        _req: &FuserRequest,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        match self.send_request(Operation::ReadDir { ino, offset }) {
            Ok(ResponseData::DirEntries(entries)) => {
                for (i, entry) in entries.iter().enumerate() {
                    let entry_offset = offset + i as i64 + 1;
                    let kind = Self::convert_file_type(&entry.kind);

                    if reply.add(entry.ino, entry_offset, kind, &entry.name) {
                        break; // Buffer full
                    }
                }
                reply.ok();
            }
            Ok(_) => reply.error(libc::EIO),
            Err(e) => {
                eprintln!("readdir error: {:#}", e);
                reply.error(libc::EIO);
            }
        }
    }

    fn open(&mut self, _req: &FuserRequest, ino: u64, flags: i32, reply: ReplyOpen) {
        match self.send_request(Operation::Open { ino, flags: flags as u32 }) {
            Ok(ResponseData::FileHandle(fh)) => {
                reply.opened(fh, 0);
            }
            Ok(_) => reply.error(libc::EIO),
            Err(e) => {
                eprintln!("open error: {:#}", e);
                reply.error(libc::ENOENT);
            }
        }
    }

    fn read(
        &mut self,
        _req: &FuserRequest,
        ino: u64,
        fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        match self.send_request(Operation::Read { ino, fh, offset, size }) {
            Ok(ResponseData::Data(data)) => {
                reply.data(&data);
            }
            Ok(_) => reply.error(libc::EIO),
            Err(e) => {
                eprintln!("read error: {:#}", e);
                reply.error(libc::EIO);
            }
        }
    }

    fn release(
        &mut self,
        _req: &FuserRequest,
        ino: u64,
        fh: u64,
        _flags: i32,
        _lock_owner: Option<u64>,
        _flush: bool,
        reply: fuser::ReplyEmpty,
    ) {
        match self.send_request(Operation::Release { ino, fh }) {
            Ok(_) => reply.ok(),
            Err(e) => {
                eprintln!("release error: {:#}", e);
                reply.error(libc::EIO);
            }
        }
    }
}

/// Mount the FUSE filesystem
pub fn mount_fuse(vsock_path: &Path, mount_point: &Path) -> Result<()> {
    let client = VsockFuseClient::new(vsock_path)?;

    println!("Mounting FUSE filesystem at {}", mount_point.display());

    let options = vec![
        fuser::MountOption::FSName("anylinuxfs".to_string()),
        fuser::MountOption::AutoUnmount,
    ];

    fuser::mount2(client, mount_point, &options)
        .context("Failed to mount FUSE filesystem")?;

    Ok(())
}
