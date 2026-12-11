//! NT services as Sunbeam's ntdll calls them: `syscall` with the service
//! number in eax and the Windows x64 arguments (r10 = first, rdx, r8,
//! r9, the rest on the stack after the 32-byte home area).

pub const NT_CLOSE: usize = 0;
pub const NT_WRITE_FILE: usize = 1;
pub const NT_READ_FILE: usize = 2;
pub const NT_ALLOCATE_VIRTUAL_MEMORY: usize = 3;
pub const NT_FREE_VIRTUAL_MEMORY: usize = 4;
pub const NT_TERMINATE_PROCESS: usize = 5;
/// SbCreateThread(start, parameter, &thread_id) -> handle (or error)
pub const SB_CREATE_THREAD: usize = 6;
pub const NT_CREATE_EVENT: usize = 7;
pub const NT_SET_EVENT: usize = 8;
pub const NT_RESET_EVENT: usize = 9;
pub const NT_WAIT_FOR_SINGLE_OBJECT: usize = 10;
pub const NT_DELAY_EXECUTION: usize = 11;
pub const NT_QUERY_PERFORMANCE_COUNTER: usize = 12;
pub const NT_QUERY_SYSTEM_TIME: usize = 13;
pub const NT_CREATE_FILE: usize = 14;
/// SbQueryFileSize(handle, &size)
pub const SB_QUERY_FILE_SIZE: usize = 15;
pub const NT_TERMINATE_THREAD: usize = 16;
pub const NT_PROTECT_VIRTUAL_MEMORY: usize = 17;
pub const NT_WAIT_FOR_MULTIPLE_OBJECTS: usize = 18;
pub const NT_CREATE_MUTANT: usize = 19;
pub const NT_RELEASE_MUTANT: usize = 20;
/// SbDeleteFile(object_attributes)
pub const SB_DELETE_FILE: usize = 21;
pub const NT_YIELD_EXECUTION: usize = 22;

// NTSTATUS
pub const STATUS_SUCCESS: u32 = 0;
pub const STATUS_TIMEOUT: u32 = 0x0000_0102;
pub const STATUS_PENDING: u32 = 0x0000_0103;
pub const STATUS_END_OF_FILE: u32 = 0xC000_0011;
pub const STATUS_INVALID_HANDLE: u32 = 0xC000_0008;
pub const STATUS_INVALID_PARAMETER: u32 = 0xC000_000D;
pub const STATUS_NO_MEMORY: u32 = 0xC000_0017;
pub const STATUS_ACCESS_VIOLATION: u32 = 0xC000_0005;
pub const STATUS_ACCESS_DENIED: u32 = 0xC000_0022;
pub const STATUS_OBJECT_NAME_INVALID: u32 = 0xC000_0033;
pub const STATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xC000_0034;
pub const STATUS_OBJECT_NAME_COLLISION: u32 = 0xC000_0035;
pub const STATUS_OBJECT_PATH_NOT_FOUND: u32 = 0xC000_003A;
pub const STATUS_MUTANT_NOT_OWNED: u32 = 0xC000_0046;
pub const STATUS_NOT_IMPLEMENTED: u32 = 0xC000_0002;
pub const STATUS_INVALID_IMAGE_FORMAT: u32 = 0xC000_007B;
pub const STATUS_DLL_NOT_FOUND: u32 = 0xC000_0135;
pub const STATUS_ENTRYPOINT_NOT_FOUND: u32 = 0xC000_0139;
pub const STATUS_FILE_IS_A_DIRECTORY: u32 = 0xC000_00BA;

/// Wait results: STATUS_WAIT_0 + index, STATUS_ABANDONED_WAIT_0 + index.
pub const STATUS_WAIT_0: u32 = 0;
