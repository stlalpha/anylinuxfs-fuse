# vsock-FUSE Implementation Plan

## Overview
Replace NFS-based filesystem mounting with a custom vsock-based FUSE solution for significantly improved I/O performance.

## Architecture

### Current (NFS-based):
```
macOS Application
    ↓
macOS NFS Client (localhost:2049)
    ↓
gvproxy (userspace networking/port forwarding)
    ↓
Alpine Linux VM (libkrun hypervisor)
    ↓
NFS Server (nfs-utils) inside VM
    ↓
VFS layer → ext4/btrfs driver → virtio-blk → disk
```

### Proposed (vsock-FUSE):
```
macOS Application
    ↓
macOS Kernel VFS
    ↓
FUSE Client (macOS userspace)
    ↓
Unix Socket (/tmp/anylinuxfs-xxx-vsock)
    ↓ (libkrun bridges)
vsock port 12701
    ↓
FUSE Server Daemon (VM userspace)
    ↓
VFS layer → ext4/btrfs driver → virtio-blk → disk
```

### Performance Benefits:
- **Eliminates**: NFS RPC overhead, TCP/IP stack, gvproxy packet processing
- **Keeps**: vsock overhead (minimal compared to network stack)
- **Estimated**: 3-10x faster for small file operations

## Protocol Design

### Wire Protocol
Use a simple binary protocol over vsock with the following structure:

```rust
// Request format (macOS → VM)
struct Request {
    id: u64,              // Request ID for matching responses
    op: Operation,        // Operation type (see below)
    payload: Vec<u8>,     // Operation-specific data
}

// Response format (VM → macOS)
struct Response {
    id: u64,              // Matching request ID
    status: i32,          // 0 = success, negative = -errno
    data: Vec<u8>,        // Response data
}

// Operations matching FUSE operations
enum Operation {
    Lookup,     // Look up a directory entry
    GetAttr,    // Get file attributes
    ReadDir,    // Read directory entries
    Open,       // Open a file
    Read,       // Read file data
    Write,      // Write file data
    Release,    // Close a file
    Create,     // Create a file
    Unlink,     // Delete a file
    Mkdir,      // Create a directory
    Rmdir,      // Remove a directory
    Rename,     // Rename a file
    // ... more operations as needed
}
```

### Serialization
Use `bincode` or `serde_json` for simple serialization:
- **bincode**: Smaller, faster, binary
- **serde_json**: Easier to debug, human-readable

**Recommendation**: Start with `serde_json` for debugging, optimize to `bincode` later.

## Implementation Components

### 1. VM Side: FUSE Server Daemon (vmproxy)

**File**: `vmproxy/src/fuse_server.rs` (new)

**Responsibilities**:
1. Listen on vsock port 12701
2. Accept connections from macOS FUSE client
3. Handle file operation requests
4. Perform operations on mounted filesystem at `/mnt/{label}`
5. Return results

**Key Functions**:
```rust
pub struct FuseServer {
    mount_point: PathBuf,
    listener: VsockListener,
}

impl FuseServer {
    pub fn new(mount_point: PathBuf, port: u32) -> Result<Self>;
    pub fn run(&self) -> Result<()>;  // Main server loop

    // Operation handlers
    fn handle_lookup(&self, parent: u64, name: &str) -> Result<FileAttr>;
    fn handle_getattr(&self, ino: u64) -> Result<FileAttr>;
    fn handle_readdir(&self, ino: u64) -> Result<Vec<DirEntry>>;
    fn handle_read(&self, ino: u64, offset: u64, size: u32) -> Result<Vec<u8>>;
    // ... etc
}
```

**Dependencies to Add**:
```toml
serde_json = "1.0"  # or bincode
```

**Integration Point**:
- Replace `entrypoint.sh` NFS server startup (vmproxy/src/main.rs:735)
- Keep network initialization for now (might remove gvproxy dependency later)

### 2. macOS Side: FUSE Client (anylinuxfs)

**File**: `anylinuxfs/src/fuse_client.rs` (new)

**Responsibilities**:
1. Implement `fuser::Filesystem` trait
2. Connect to VM via Unix socket
3. Translate FUSE operations to protocol requests
4. Send requests via vsock, receive responses
5. Return results to macOS kernel

**Key Structure**:
```rust
pub struct VsockFuseClient {
    stream: Arc<Mutex<UnixStream>>,
    next_request_id: AtomicU64,
    mount_point: PathBuf,
}

impl fuser::Filesystem for VsockFuseClient {
    fn lookup(&mut self, _req: &Request, parent: u64, name: &OsStr, reply: ReplyEntry) {
        // Send lookup request to VM
        // Receive response
        // Reply with file attributes
    }

    fn getattr(&mut self, _req: &Request, ino: u64, reply: ReplyAttr) {
        // Similar pattern
    }

    // ... implement other operations
}

impl VsockFuseClient {
    pub fn mount(vsock_path: &Path, mount_point: &Path) -> Result<()> {
        let client = Self::new(vsock_path)?;
        fuser::mount2(client, mount_point, &[])?;
        Ok(())
    }
}
```

**Dependencies to Add**:
```toml
fuser = "0.15"      # FUSE library
serde_json = "1.0"  # Matching VM side
```

**Integration Point**:
- Replace `mount_nfs()` function (anylinuxfs/src/main.rs:1401)
- Use `fuser::mount2()` instead of NFS mount command

### 3. Shared Protocol Module

**File**: `common-utils/src/fuse_protocol.rs` (new)

**Responsibilities**:
- Define protocol structures
- Serialization/deserialization helpers
- Operation enums
- Error codes

**Shared Between**: vmproxy and anylinuxfs

## Implementation Phases

### Phase 1: Basic Infrastructure (Week 1)
**Goal**: Establish vsock communication and basic FUSE framework

**Tasks**:
1. Add protocol definitions to `common-utils/src/fuse_protocol.rs`
2. Create VM-side vsock listener skeleton in `vmproxy/src/fuse_server.rs`
3. Create macOS FUSE client skeleton in `anylinuxfs/src/fuse_client.rs`
4. Implement basic vsock request/response communication
5. Add unit tests for protocol serialization

**Milestone**: Can send a simple ping request from macOS to VM and get response

### Phase 2: Read-Only Operations (Week 2)
**Goal**: Implement read-only filesystem access

**Operations to Implement**:
1. `lookup` - Look up directory entries by name
2. `getattr` - Get file/directory attributes (size, permissions, timestamps)
3. `readdir` - List directory contents
4. `open` - Open files for reading
5. `read` - Read file data
6. `release` - Close files

**Testing**:
- Mount an ext4 filesystem
- `ls -la` directory listings
- `cat` file contents
- `find` recursive directory traversal
- Verify file attributes with `stat`

**Milestone**: Can browse and read files from mounted ext4 filesystem

### Phase 3: Write Operations (Week 3)
**Goal**: Implement write support

**Operations to Implement**:
1. `create` - Create new files
2. `write` - Write file data
3. `setattr` - Modify file attributes (size, permissions, timestamps)
4. `unlink` - Delete files
5. `mkdir` - Create directories
6. `rmdir` - Remove directories
7. `rename` - Rename/move files

**Testing**:
- Create files with `touch`, `echo >`
- Write data with `dd`, `cp`
- Delete files with `rm`
- Create/remove directories
- Rename files/directories
- Test with real-world workloads

**Milestone**: Full read-write filesystem access works correctly

### Phase 4: Advanced Features (Week 4)
**Goal**: Implement remaining operations for full compatibility

**Operations to Implement**:
1. `symlink` / `readlink` - Symbolic link support
2. `link` - Hard link support
3. `statfs` - Filesystem statistics
4. `fsync` / `flush` - Data synchronization
5. `opendir` / `releasedir` - Directory handle management

**Optimizations**:
1. Connection pooling (multiple concurrent operations)
2. Request pipelining
3. Response caching for getattr/lookup
4. Batch readdir responses

**Testing**:
- Create symlinks
- Test hard links
- Verify `df` shows correct disk usage
- Test with `sync`, `fsync`
- Performance benchmarking vs NFS

**Milestone**: Feature-complete, performance-optimized implementation

### Phase 5: Integration & Cleanup (Week 5)
**Goal**: Polish and prepare for PR

**Tasks**:
1. Remove NFS dependencies (docker-nfs-server, nfs-utils packages)
2. Remove gvproxy dependency (no longer need network ports)
3. Update configuration/command-line arguments
4. Error handling improvements
5. Documentation updates
6. Integration tests
7. Performance benchmarking report

**Testing**:
- All filesystem types (ext4, btrfs, ntfs3, xfs, ZFS)
- LUKS encrypted volumes
- LVM volumes
- RAID arrays
- ZFS datasets with compression/encryption

**Milestone**: Ready for pull request

## File Structure Changes

### New Files:
```
common-utils/src/fuse_protocol.rs    # Shared protocol definitions
vmproxy/src/fuse_server.rs           # VM-side FUSE server
anylinuxfs/src/fuse_client.rs        # macOS-side FUSE client
```

### Modified Files:
```
vmproxy/src/main.rs                  # Replace NFS with FUSE server
vmproxy/Cargo.toml                   # Add dependencies
anylinuxfs/src/main.rs               # Replace mount_nfs() with FUSE mount
anylinuxfs/Cargo.toml                # Add fuser dependency
init-rootfs/default-alpine-packages.txt  # Remove nfs-utils (later phase)
```

### Removed Later:
```
init-rootfs/entrypoint.sh download   # NFS server no longer needed
```

## Dependencies

### vmproxy (Add to Cargo.toml):
```toml
serde = "1.0.219"        # Already present
serde_json = "1.0"       # For protocol serialization
# OR bincode = "1.3"     # Alternative: binary serialization
```

### anylinuxfs (Add to Cargo.toml):
```toml
fuser = "0.15"           # FUSE library for macOS
serde_json = "1.0"       # Already present
```

## Testing Strategy

### Unit Tests:
- Protocol serialization/deserialization
- Individual operation handlers
- Error code translation

### Integration Tests:
- Full mount/unmount cycle
- File operations (create, read, write, delete)
- Directory operations
- Permission handling
- Concurrent operations

### Performance Tests:
- Small file operations (measure vs NFS baseline)
- Large file transfers
- Metadata-heavy workloads (find, ls -R)
- Concurrent I/O

### Compatibility Tests:
- All supported filesystem types
- Encrypted volumes
- LVM/RAID
- ZFS with various features

## Risks & Mitigations

### Risk 1: FUSE Performance on macOS
**Mitigation**: Profile early, implement caching, batch operations

### Risk 2: Protocol Complexity
**Mitigation**: Start simple (json), iterate based on profiling

### Risk 3: Concurrent Access
**Mitigation**: Use connection pooling, test with parallel I/O

### Risk 4: Error Handling
**Mitigation**: Comprehensive errno mapping, graceful degradation

## Success Criteria

1. ✅ All filesystem operations work correctly
2. ✅ 3-5x performance improvement over NFS for small files
3. ✅ No regressions for large file transfers
4. ✅ All existing filesystem types still supported
5. ✅ Clean, maintainable code ready for PR

## Next Steps

Ready to proceed with implementation. Confirm:
1. Should we start with Phase 1 (basic infrastructure)?
2. Any specific concerns or requirements?
3. Preference for JSON vs binary protocol?
