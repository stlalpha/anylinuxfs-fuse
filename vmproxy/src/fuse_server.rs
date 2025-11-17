use anyhow::{Context, Result, anyhow};
use common_utils::fuse_protocol::{
    DirEntry, FileAttr, FileType, Operation, Request, Response, ResponseData,
};
use libc::VMADDR_CID_ANY;
use std::collections::HashMap;
use std::fs;
use std::io::BufReader;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use vsock::{VsockAddr, VsockListener, VsockStream};

/// FUSE server that runs in the VM and handles filesystem operations
pub struct FuseServer {
    mount_point: PathBuf,
    port: u32,
    /// Map of file handles to open files (fh -> path)
    open_files: Arc<Mutex<HashMap<u64, PathBuf>>>,
    next_fh: AtomicU64,
}

impl FuseServer {
    /// Create a new FUSE server for the given mount point
    pub fn new(mount_point: PathBuf, port: u32) -> Self {
        Self {
            mount_point,
            port,
            open_files: Arc::new(Mutex::new(HashMap::new())),
            next_fh: AtomicU64::new(1),
        }
    }

    /// Start the FUSE server and listen for connections
    pub fn run(&self) -> Result<()> {
        let addr = VsockAddr::new(VMADDR_CID_ANY, self.port);
        let listener = VsockListener::bind(&addr)
            .context(format!("Failed to bind vsock listener on port {}", self.port))?;

        println!("FUSE server listening on vsock port {}", self.port);

        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    if let Err(e) = self.handle_connection(stream) {
                        eprintln!("Error handling connection: {:#}", e);
                    }
                }
                Err(e) => {
                    eprintln!("Error accepting connection: {:#}", e);
                }
            }
        }

        Ok(())
    }

    /// Handle a single client connection
    fn handle_connection(&self, stream: VsockStream) -> Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut writer = stream;

        loop {
            // Read request
            let request = match Request::read_from(&mut reader) {
                Ok(req) => req,
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    // Client disconnected
                    break;
                }
                Err(e) => {
                    return Err(e).context("Failed to read request");
                }
            };

            // Handle request and generate response
            let response = self.handle_request(&request);

            // Send response
            response.write_to(&mut writer)
                .context("Failed to write response")?;
        }

        Ok(())
    }

    /// Handle a single request
    fn handle_request(&self, request: &Request) -> Response {
        let result = match &request.op {
            Operation::Ping => Ok(ResponseData::Pong),
            Operation::GetAttr { ino } => self.handle_getattr(*ino),
            Operation::Lookup { parent, name } => self.handle_lookup(*parent, name),
            Operation::ReadDir { ino, offset } => self.handle_readdir(*ino, *offset),
            Operation::Open { ino, flags } => self.handle_open(*ino, *flags),
            Operation::Read { ino: _, fh, offset, size } => self.handle_read(*fh, *offset, *size),
            Operation::Release { ino: _, fh } => self.handle_release(*fh),
            _ => Err(libc::ENOSYS), // Not implemented yet
        };

        match result {
            Ok(data) => Response::ok(request.id, data),
            Err(errno) => Response::error(request.id, errno),
        }
    }

    /// Get the path for an inode (for now, inode == hash of path)
    fn inode_to_path(&self, ino: u64) -> Result<PathBuf, i32> {
        if ino == 1 {
            // Root inode
            Ok(self.mount_point.clone())
        } else {
            // For now, we store path info in open files
            // This is a simplified implementation - a full implementation
            // would maintain an inode table
            Err(libc::ENOENT)
        }
    }

    /// Get the real filesystem path for a given parent inode and name
    fn resolve_path(&self, parent: u64, name: &str) -> Result<PathBuf, i32> {
        let parent_path = self.inode_to_path(parent)?;
        Ok(parent_path.join(name))
    }

    /// Convert filesystem metadata to FileAttr
    fn metadata_to_attr(path: &Path, metadata: &fs::Metadata) -> FileAttr {
        // Use a simple hash of the path as the inode for now
        let ino = if path.to_str() == Some("/mnt") || path.components().count() <= 2 {
            1 // Root inode
        } else {
            // Simple hash for inode
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            path.hash(&mut hasher);
            hasher.finish()
        };

        FileAttr {
            ino,
            size: metadata.len(),
            blocks: metadata.blocks(),
            atime: metadata.atime(),
            mtime: metadata.mtime(),
            ctime: metadata.ctime(),
            mode: metadata.permissions().mode(),
            nlink: metadata.nlink() as u32,
            uid: metadata.uid(),
            gid: metadata.gid(),
            rdev: metadata.rdev() as u32,
            blksize: metadata.blksize() as u32,
        }
    }

    /// Convert FileType to our FileType enum
    fn file_type_to_kind(ft: &fs::FileType) -> FileType {
        if ft.is_dir() {
            FileType::Directory
        } else if ft.is_file() {
            FileType::RegularFile
        } else if ft.is_symlink() {
            FileType::Symlink
        } else if ft.is_block_device() {
            FileType::BlockDevice
        } else if ft.is_char_device() {
            FileType::CharDevice
        } else if ft.is_fifo() {
            FileType::NamedPipe
        } else if ft.is_socket() {
            FileType::Socket
        } else {
            FileType::RegularFile
        }
    }

    /// Handle getattr operation
    fn handle_getattr(&self, ino: u64) -> Result<ResponseData, i32> {
        let path = self.inode_to_path(ino)?;

        let metadata = fs::metadata(&path).map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?;

        Ok(ResponseData::Attr(Self::metadata_to_attr(&path, &metadata)))
    }

    /// Handle lookup operation
    fn handle_lookup(&self, parent: u64, name: &str) -> Result<ResponseData, i32> {
        let path = self.resolve_path(parent, name)?;

        let metadata = fs::metadata(&path).map_err(|e| e.raw_os_error().unwrap_or(libc::ENOENT))?;

        Ok(ResponseData::Attr(Self::metadata_to_attr(&path, &metadata)))
    }

    /// Handle readdir operation
    fn handle_readdir(&self, ino: u64, offset: i64) -> Result<ResponseData, i32> {
        let path = self.inode_to_path(ino)?;

        let entries = fs::read_dir(&path)
            .map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?;

        let mut dir_entries = Vec::new();

        // Add . and .. entries
        if offset == 0 {
            dir_entries.push(DirEntry {
                ino: ino,
                name: ".".to_string(),
                kind: FileType::Directory,
            });
            dir_entries.push(DirEntry {
                ino: ino, // Should be parent inode, but simplified for now
                name: "..".to_string(),
                kind: FileType::Directory,
            });
        }

        for (i, entry) in entries.enumerate().skip(offset.max(0) as usize) {
            let entry = entry.map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?;
            let file_type = entry.file_type().map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?;
            let name = entry.file_name().to_string_lossy().to_string();

            // Compute inode for entry
            let entry_path = entry.path();
            let metadata = fs::metadata(&entry_path).map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?;
            let attr = Self::metadata_to_attr(&entry_path, &metadata);

            dir_entries.push(DirEntry {
                ino: attr.ino,
                name,
                kind: Self::file_type_to_kind(&file_type),
            });

            // Limit entries per call to avoid huge responses
            if i >= 1000 {
                break;
            }
        }

        Ok(ResponseData::DirEntries(dir_entries))
    }

    /// Handle open operation
    fn handle_open(&self, ino: u64, _flags: u32) -> Result<ResponseData, i32> {
        let path = self.inode_to_path(ino)?;

        // Verify file exists
        fs::metadata(&path).map_err(|e| e.raw_os_error().unwrap_or(libc::ENOENT))?;

        // Allocate file handle
        let fh = self.next_fh.fetch_add(1, Ordering::SeqCst);

        // Store file handle -> path mapping
        self.open_files.lock().unwrap().insert(fh, path);

        Ok(ResponseData::FileHandle(fh))
    }

    /// Handle read operation
    fn handle_read(&self, fh: u64, offset: i64, size: u32) -> Result<ResponseData, i32> {
        // Get path from file handle
        let path = {
            let open_files = self.open_files.lock().unwrap();
            open_files.get(&fh).cloned().ok_or(libc::EBADF)?
        };

        // Read file data
        let data = fs::read(&path).map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?;

        // Apply offset and size
        let start = offset.max(0) as usize;
        let end = (start + size as usize).min(data.len());

        let chunk = if start < data.len() {
            data[start..end].to_vec()
        } else {
            Vec::new()
        };

        Ok(ResponseData::Data(chunk))
    }

    /// Handle release (close) operation
    fn handle_release(&self, fh: u64) -> Result<ResponseData, i32> {
        // Remove file handle
        self.open_files.lock().unwrap().remove(&fh);

        Ok(ResponseData::Ok)
    }
}
