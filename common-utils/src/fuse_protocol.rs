use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// Request ID for matching requests with responses
pub type RequestId = u64;

/// File attributes matching FUSE file attributes
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileAttr {
    pub ino: u64,
    pub size: u64,
    pub blocks: u64,
    pub atime: i64,
    pub mtime: i64,
    pub ctime: i64,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u32,
    pub blksize: u32,
}

/// Directory entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirEntry {
    pub ino: u64,
    pub name: String,
    pub kind: FileType,
}

/// File type enumeration
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum FileType {
    RegularFile,
    Directory,
    Symlink,
    BlockDevice,
    CharDevice,
    NamedPipe,
    Socket,
}

/// FUSE operations that can be requested
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Operation {
    /// Look up a directory entry by name and get its attributes
    Lookup { parent: u64, name: String },

    /// Get file attributes
    GetAttr { ino: u64 },

    /// Read directory entries
    ReadDir { ino: u64, offset: i64 },

    /// Open a file (returns file handle)
    Open { ino: u64, flags: u32 },

    /// Read data from a file
    Read { ino: u64, fh: u64, offset: i64, size: u32 },

    /// Write data to a file
    Write { ino: u64, fh: u64, offset: i64, data: Vec<u8> },

    /// Close a file
    Release { ino: u64, fh: u64 },

    /// Create a file
    Create { parent: u64, name: String, mode: u32, flags: u32 },

    /// Delete a file
    Unlink { parent: u64, name: String },

    /// Create a directory
    Mkdir { parent: u64, name: String, mode: u32 },

    /// Remove a directory
    Rmdir { parent: u64, name: String },

    /// Rename a file or directory
    Rename { parent: u64, name: String, newparent: u64, newname: String },

    /// Set file attributes
    SetAttr { ino: u64, mode: Option<u32>, uid: Option<u32>, gid: Option<u32>, size: Option<u64>, atime: Option<i64>, mtime: Option<i64> },

    /// Read symbolic link
    ReadLink { ino: u64 },

    /// Create symbolic link
    Symlink { parent: u64, name: String, link: String },

    /// Get filesystem statistics
    StatFs,

    /// Sync file contents
    Fsync { ino: u64, fh: u64, datasync: bool },

    /// Flush file
    Flush { ino: u64, fh: u64 },

    /// Ping (for testing connectivity)
    Ping,
}

/// Response data for different operations
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ResponseData {
    /// Success with no data
    Ok,

    /// File attributes
    Attr(FileAttr),

    /// Directory entries
    DirEntries(Vec<DirEntry>),

    /// File handle
    FileHandle(u64),

    /// Data read from file
    Data(Vec<u8>),

    /// Number of bytes written
    Written(u32),

    /// Symbolic link target
    Link(String),

    /// Filesystem statistics
    StatFs {
        blocks: u64,
        bfree: u64,
        bavail: u64,
        files: u64,
        ffree: u64,
        bsize: u32,
        namelen: u32,
        frsize: u32,
    },

    /// Pong response for ping
    Pong,
}

/// Request sent from client to server
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: RequestId,
    pub op: Operation,
}

/// Response sent from server to client
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: RequestId,
    pub result: Result<ResponseData, i32>,
}

impl Request {
    pub fn new(id: RequestId, op: Operation) -> Self {
        Self { id, op }
    }

    /// Serialize and write request to a writer
    pub fn write_to<W: Write>(&self, writer: &mut W) -> io::Result<()> {
        let json = serde_json::to_string(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        // Write length prefix (4 bytes) then JSON data
        let len = json.len() as u32;
        writer.write_all(&len.to_le_bytes())?;
        writer.write_all(json.as_bytes())?;
        writer.flush()?;

        Ok(())
    }

    /// Read and deserialize request from a reader
    pub fn read_from<R: Read>(reader: &mut R) -> io::Result<Self> {
        // Read length prefix
        let mut len_buf = [0u8; 4];
        reader.read_exact(&mut len_buf)?;
        let len = u32::from_le_bytes(len_buf) as usize;

        // Sanity check: refuse to read more than 100MB
        if len > 100 * 1024 * 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "request too large"));
        }

        // Read JSON data
        let mut json_buf = vec![0u8; len];
        reader.read_exact(&mut json_buf)?;

        let request = serde_json::from_slice(&json_buf)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        Ok(request)
    }
}

impl Response {
    pub fn ok(id: RequestId, data: ResponseData) -> Self {
        Self {
            id,
            result: Ok(data),
        }
    }

    pub fn error(id: RequestId, errno: i32) -> Self {
        Self {
            id,
            result: Err(errno),
        }
    }

    /// Serialize and write response to a writer
    pub fn write_to<W: Write>(&self, writer: &mut W) -> io::Result<()> {
        let json = serde_json::to_string(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        // Write length prefix (4 bytes) then JSON data
        let len = json.len() as u32;
        writer.write_all(&len.to_le_bytes())?;
        writer.write_all(json.as_bytes())?;
        writer.flush()?;

        Ok(())
    }

    /// Read and deserialize response from a reader
    pub fn read_from<R: Read>(reader: &mut R) -> io::Result<Self> {
        // Read length prefix
        let mut len_buf = [0u8; 4];
        reader.read_exact(&mut len_buf)?;
        let len = u32::from_le_bytes(len_buf) as usize;

        // Sanity check: refuse to read more than 100MB
        if len > 100 * 1024 * 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "response too large"));
        }

        // Read JSON data
        let mut json_buf = vec![0u8; len];
        reader.read_exact(&mut json_buf)?;

        let response = serde_json::from_slice(&json_buf)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        Ok(response)
    }
}
