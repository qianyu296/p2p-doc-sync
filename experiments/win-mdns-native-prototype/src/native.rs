//! Never compiled into the production app. The Win32 callback/request arena
//! is intentionally retained to process exit, because the cancellation docs
//! do not promise terminal callback delivery. Require a dedicated bounded
//! helper process before ever invoking this prototype on real hardware.
use super::{private_unicast, Record, SERVICE};
use crate::{
    lifecycle::{Action, Completion, Lifecycle, Stage},
    NodeId,
};
use std::{
    cell::UnsafeCell,
    ffi::c_void,
    net::IpAddr,
    panic::{catch_unwind, AssertUnwindSafe},
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{DNS_REQUEST_PENDING, ERROR_CANCELLED, ERROR_SUCCESS},
    NetworkManagement::Dns::{
        DnsServiceConstructInstance, DnsServiceDeRegister, DnsServiceFreeInstance,
        DnsServiceRegister, DnsServiceRegisterCancel, DNS_QUERY_REQUEST_VERSION1,
        DNS_SERVICE_CANCEL, DNS_SERVICE_INSTANCE, DNS_SERVICE_REGISTER_REQUEST, IP6_ADDRESS,
    },
};

const OPERATION_TIMEOUT: Duration = Duration::from_secs(5);
// At most one process-lifetime arena in the prototype. A real supervisor must
// stop/recreate the isolated helper for a new epoch, never reuse the arena.
static CLAIMED: AtomicBool = AtomicBool::new(false);

struct Expected {
    instance: Vec<u16>,
    host: Vec<u16>,
    key: Vec<u16>,
    value: Vec<u16>,
    ip: IpAddr,
    port: u16,
    interface: u32,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn synthetic_label(text: &str, prefix: &str) -> bool {
    let Some(tag) = text.strip_prefix(prefix) else {
        return false;
    };
    tag.len() == 32
        && tag
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Expected {
    // The caller is restricted to planner-produced records. Validate the
    // precise contract again before handing anything to Windows.
    fn from_record(record: &Record) -> Result<Self, &'static str> {
        let id = record
            .txt
            .strip_prefix("id=")
            .ok_or("invalid identity TXT")?;
        let parsed: NodeId = id.parse().map_err(|_| "invalid NodeId")?;
        if id.len() != 64 || parsed.to_string() != id {
            return Err("noncanonical NodeId");
        }
        let label = record
            .instance
            .strip_suffix(&format!(".{SERVICE}"))
            .ok_or("invalid service name")?;
        let host = record
            .host
            .strip_suffix(".local.")
            .ok_or("invalid host name")?;
        if record.service != SERVICE
            || record.interface_index == 0
            || record.port == 0
            || !private_unicast(record.address)
            || !synthetic_label(label, "ds-")
            || !synthetic_label(host, "ds-host-")
            || label.strip_prefix("ds-") != host.strip_prefix("ds-host-")
        {
            return Err("invalid synthetic local advertisement");
        }
        Ok(Self {
            // Windows docs express names ending '.local' without root dot;
            // the callback checker permits a sole final dot from the API.
            instance: wide(record.instance.trim_end_matches('.')),
            host: wide(record.host.trim_end_matches('.')),
            key: wide("id"),
            value: wide(id),
            ip: record.address,
            port: record.port,
            interface: record.interface_index,
        })
    }
}

struct OwnedInstance(*mut DNS_SERVICE_INSTANCE);
impl Drop for OwnedInstance {
    fn drop(&mut self) {
        // Used only for construction failures / construction-only tests.
        // After register, the entire frame is retained for process lifetime.
        if !self.0.is_null() {
            unsafe { DnsServiceFreeInstance(self.0) };
        }
    }
}

struct CallbackInstance(*const DNS_SERVICE_INSTANCE);
impl Drop for CallbackInstance {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // API requires caller to free non-null callback instances. The
            // original request-owned pointer is excluded before creating RAII.
            unsafe { DnsServiceFreeInstance(self.0) };
        }
    }
}

struct Context {
    expected: Expected,
    original_address: usize,
    stage: AtomicU8,
    events: SyncSender<Completion>,
    fault: AtomicBool,
}

struct Backing {
    // Stable storage for explicit address and TXT pointer arrays; expected
    // wide string allocation is separately stable in the Box<Context>.
    ip4: u32,
    ip6: IP6_ADDRESS,
    keys: [*const u16; 1],
    values: [*const u16; 1],
}

struct Frame {
    request: DNS_SERVICE_REGISTER_REQUEST,
    cancel: UnsafeCell<DNS_SERVICE_CANCEL>,
    context: Box<Context>,
    _instance: OwnedInstance,
    _backing: Box<Backing>,
}

impl Frame {
    // DnsServiceConstructInstance allocates data. It does not register/send.
    fn construct(
        record: &Record,
        sender: SyncSender<Completion>,
    ) -> Result<Box<Self>, &'static str> {
        let expected = Expected::from_record(record)?;
        let mut context = Box::new(Context {
            expected,
            original_address: 0,
            stage: AtomicU8::new(0),
            events: sender,
            fault: AtomicBool::new(false),
        });
        let mut backing = Box::new(Backing {
            ip4: 0,
            ip6: IP6_ADDRESS { IP6Byte: [0; 16] },
            keys: [context.expected.key.as_ptr()],
            values: [context.expected.value.as_ptr()],
        });
        let (ip4, ip6) = match record.address {
            // Microsoft's DNS-specific IP4_ADDRESS documentation describes
            // the host-order numeric 127.0.0.1 as 0x7F000001. Use that form,
            // not the WinSock sockaddr network-order value. Actual wire byte
            // order remains a mandatory capture gate before runtime use.
            IpAddr::V4(ip) => {
                backing.ip4 = u32::from(ip);
                (&backing.ip4 as *const u32, ptr::null())
            }
            IpAddr::V6(ip) => {
                backing.ip6 = IP6_ADDRESS {
                    IP6Byte: ip.octets(),
                };
                (ptr::null(), &backing.ip6 as *const IP6_ADDRESS)
            }
        };
        // SAFETY: stable UTF-16 NUL-terminated synthetic buffers, one TXT
        // pointer pair, explicit address of exactly one family, port > 0.
        // The other address is absent (null). Keep all input memory regardless
        // of what the OS chooses to copy. No data from external DNS is passed.
        let instance = unsafe {
            DnsServiceConstructInstance(
                context.expected.instance.as_ptr(),
                context.expected.host.as_ptr(),
                ip4,
                ip6,
                record.port,
                0,
                0,
                1,
                backing.keys.as_ptr(),
                backing.values.as_ptr(),
            )
        };
        if instance.is_null() {
            return Err("native instance allocation failed");
        }
        let instance = OwnedInstance(instance);
        context.original_address = instance.0 as usize;
        // Validate constructor read-back before registration. Registration
        // callback must also match; OS may otherwise normalize/change fields.
        if !unsafe { matches_instance(instance.0, &context.expected) } {
            return Err("native constructed metadata differed");
        }
        let request = DNS_SERVICE_REGISTER_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1,
            InterfaceIndex: context.expected.interface,
            pServiceInstance: instance.0,
            pRegisterCompletionCallback: Some(completed),
            pQueryContext: (&*context as *const Context).cast_mut().cast::<c_void>(),
            hCredentials: ptr::null_mut(),
            unicastEnabled: 0, // official API: multicast DNS, not ordinary DNS.
        };
        Ok(Box::new(Self {
            request,
            cancel: UnsafeCell::new(DNS_SERVICE_CANCEL {
                reserved: ptr::null_mut(),
            }),
            context,
            _instance: instance,
            _backing: backing,
        }))
    }
}

// No unsafe Send/Sync implementation for Frame: a single helper thread owns
// all native invocations. Only the separately heap-stable immutable Context
// is read by its Windows callback, and mutable callback fields are atomic.
unsafe fn matches_instance(raw: *const DNS_SERVICE_INSTANCE, expected: &Expected) -> bool {
    // SAFETY: only called for a valid OS-allocated structure before register
    // or while its documented completion callback provides it.
    let Some(instance) = (unsafe { raw.as_ref() }) else {
        return false;
    };
    if instance.wPort!=expected.port || instance.wPriority!=0 || instance.wWeight!=0
        || instance.dwPropertyCount!=1 || instance.keys.is_null() || instance.values.is_null()
        // dwInterfaceIndex is described as discovery metadata; a freshly
        // DnsServiceConstructInstance sets it to zero. Request index is
        // always verified separately and nonzero. A nonzero callback mismatch
        // rejects the operation; zero is NOT proof of wire interface.
        || (instance.dwInterfaceIndex!=0 && instance.dwInterfaceIndex!=expected.interface)
    {
        return false;
    }
    let ip_matches = match expected.ip {
        IpAddr::V4(ip) => {
            !instance.ip4Address.is_null()
                && instance.ip6Address.is_null()
                && unsafe { *instance.ip4Address } == u32::from(ip)
        }
        IpAddr::V6(ip) => {
            instance.ip4Address.is_null()
                && !instance.ip6Address.is_null()
                && unsafe { (*instance.ip6Address).IP6Byte } == ip.octets()
        }
    };
    ip_matches
        && unsafe { wide_match(instance.pszInstanceName, &expected.instance, true) }
        && unsafe { wide_match(instance.pszHostName, &expected.host, true) }
        && unsafe { wide_match(*instance.keys, &expected.key, false) }
        && unsafe { wide_match(*instance.values, &expected.value, false) }
}

unsafe fn wide_match(raw: *const u16, expected: &[u16], dns_name: bool) -> bool {
    if raw.is_null() || expected.last() != Some(&0) {
        return false;
    }
    // Stop at the first mismatch/NUL, never scan arbitrary-length names.
    // The OS's contract guarantees NUL-terminated string fields.
    for (index, &want) in expected[..expected.len() - 1].iter().enumerate() {
        let actual = unsafe { *raw.add(index) };
        if actual == 0
            || if dns_name {
                actual > 127
                    || (actual as u8).to_ascii_lowercase() != (want as u8).to_ascii_lowercase()
            } else {
                actual != want
            }
        {
            return false;
        }
    }
    let end = expected.len() - 1;
    let finish = unsafe { *raw.add(end) };
    finish == 0 || dns_name && finish == u16::from(b'.') && unsafe { *raw.add(end + 1) } == 0
}

unsafe extern "system" fn completed(
    status: u32,
    context: *const c_void,
    instance: *const DNS_SERVICE_INSTANCE,
) {
    // SAFETY: every submitted request points to Context retained for process
    // lifetime; callback never takes ownership of it or dereferences freed
    // request memory. A null context violates contract: don't guess ownership.
    let Some(context) = (unsafe { context.cast::<Context>().as_ref() }) else {
        return;
    };
    let _free_copy = CallbackInstance(if instance as usize == context.original_address {
        ptr::null()
    } else {
        instance
    });
    // No panic crosses an FFI callback; no blocking send, no logging raw data.
    let result = catch_unwind(AssertUnwindSafe(|| {
        let stage = if context.stage.load(Ordering::Acquire) == 0 {
            Stage::Register
        } else {
            Stage::Deregister
        };
        let event = Completion {
            stage,
            status_success: status == ERROR_SUCCESS,
            expected_metadata: status == ERROR_SUCCESS
                && unsafe { matches_instance(instance, &context.expected) },
        };
        if context.events.try_send(event).is_err() {
            context.fault.store(true, Ordering::Release);
        }
    }));
    if result.is_err() {
        context.fault.store(true, Ordering::Release);
    }
}

struct Session {
    frame: &'static Frame,
    rx: Receiver<Completion>,
    lifecycle: Lifecycle,
    deadline: Option<Instant>,
    exit_required: bool,
}

impl Session {
    /// SAFETY (prototype; no caller in production):
    /// - process must be a dedicated capped helper, with Windows private
    ///   physical interface/bound UDP/epoch checked by the trusted provider,
    ///   and explicit opt-in. The caller must stop this helper/process on
    ///   MustExit or lost ownership/consent; not use this in the main app.
    /// - Windows packet capture must first validate address byte order,
    ///   interface, metadata, actual TTL and non-public egress on the target.
    /// - exactly one frame per helper lifetime; no registration on stale plan.
    unsafe fn begin(
        record: &Record,
        record_epoch: u64,
        current_epoch: u64,
        opted_in: bool,
    ) -> Result<Self, &'static str> {
        let mut lifecycle = Lifecycle::new();
        if lifecycle.begin(opted_in, record_epoch, current_epoch) != Action::Register {
            return Err("not opted in or stale network");
        }
        let (tx, rx) = mpsc::sync_channel(4);
        let frame = Frame::construct(record, tx)?;
        if CLAIMED.swap(true, Ordering::AcqRel) {
            return Err("helper already used");
        }
        // Once handed to OS, retain original DNS_SERVICE_INSTANCE, original
        // request, cancel storage, backing buffers, and callback context up
        // to process exit. This intentionally bounded strategy handles the
        // documented uncertainty of cancellation or delayed callbacks.
        let frame: &'static Frame = Box::leak(frame);
        let mut session = Self {
            frame,
            rx,
            lifecycle,
            deadline: None,
            exit_required: false,
        };
        session.drive(Action::Register);
        Ok(session)
    }

    fn drive(&mut self, action: Action) -> Action {
        if self.exit_required {
            return Action::MustExit;
        }
        let immediate = match action {
            Action::Register => {
                self.deadline = Some(Instant::now() + OPERATION_TIMEOUT);
                // SAFETY: fully constructed stable request/cancel memory,
                // dedicated process owns it through all native operations.
                let code =
                    unsafe { DnsServiceRegister(&self.frame.request, self.frame.cancel.get()) };
                Some(code == DNS_REQUEST_PENDING as u32)
            }
            Action::CancelPending => {
                self.deadline = Some(Instant::now() + OPERATION_TIMEOUT);
                let code = unsafe { DnsServiceRegisterCancel(self.frame.cancel.get()) };
                // Even successful cancellation is not terminal confirmation.
                // No new registration, wait for late callback or exit helper.
                Some(code == ERROR_SUCCESS || code == ERROR_CANCELLED)
            }
            Action::Deregister => {
                self.deadline = Some(Instant::now() + OPERATION_TIMEOUT);
                // Use the SAME original request, not a stack copy. Only the
                // atomic software stage changes after registration callback.
                self.frame.context.stage.store(1, Ordering::Release);
                let code = unsafe { DnsServiceDeRegister(&self.frame.request, ptr::null_mut()) };
                Some(code == DNS_REQUEST_PENDING as u32)
            }
            Action::RegistrationConfirmed => {
                self.deadline = None;
                None
            }
            Action::MustExit => {
                self.exit_required = true;
                None
            }
            Action::Nothing => None,
        };
        if let Some(accepted) = immediate {
            let next = self.lifecycle.submitted(action, accepted);
            if next == Action::MustExit {
                self.exit_required = true;
                return next;
            }
            return Action::Nothing;
        }
        action
    }

    // Dedicated caller drives from a fresh provider snapshot frequently. A
    // stale/revoked network never becomes an accepted registration.
    fn poll(&mut self, opted_in: bool, current_epoch: u64) -> Action {
        if self.exit_required {
            return Action::MustExit;
        }
        let next = self.lifecycle.invalidate(opted_in, current_epoch);
        if self.drive(next) == Action::MustExit {
            return Action::MustExit;
        }
        if self.frame.context.fault.load(Ordering::Acquire) {
            let next = self.lifecycle.uncertain();
            return self.drive(next);
        }
        match self.rx.try_recv() {
            Ok(event) => {
                // A late register success after the cancel went in flight
                // triggers deregister instead of success notification.
                let next = self.lifecycle.complete(event, opted_in, current_epoch);
                self.drive(next)
            }
            Err(TryRecvError::Disconnected) => {
                let next = self.lifecycle.uncertain();
                self.drive(next)
            }
            Err(TryRecvError::Empty) => {
                if self.deadline.is_some_and(|when| Instant::now() >= when) {
                    let next = self.lifecycle.timeout();
                    self.drive(next)
                } else {
                    Action::Nothing
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // This fixture executes only the Windows *allocation* API; it neither
    // invokes register nor creates a socket, even under Windows test CI.
    #[test]
    fn native_construct_only_explicit_ip4_ip6_txt_and_nonzero_index() {
        let s = super::super::snap(
            9,
            10,
            vec![
                super::super::addr(4, "192.168.20.15"),
                super::super::addr(8, "fd01::25"),
            ],
            &["0.0.0.0:45001", "[::]:45002"],
        );
        let records = super::super::plan_at(true, 9, 10, Some(&s));
        assert_eq!(records.len(), 2);
        for rec in records {
            let (tx, _rx) = mpsc::sync_channel(4);
            let frame = Frame::construct(&rec, tx).unwrap();
            assert_eq!(frame.request.unicastEnabled, 0);
            assert_eq!(frame.request.InterfaceIndex, rec.interface_index);
            assert_eq!(frame.request.Version, DNS_QUERY_REQUEST_VERSION1);
            assert!(!frame.request.pServiceInstance.is_null());
            assert_eq!(frame.request.pServiceInstance, frame._instance.0);
            assert!(unsafe { matches_instance(frame._instance.0, &frame.context.expected) });
            // No callbacks can exist: construct only, no DnsServiceRegister.
            // RAII frees allocation immediately and safely here.
        }
    }
}
