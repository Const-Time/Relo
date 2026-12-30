//! Delegate IMFActivate's inherited attribute store to Media Foundation.
//! Preserve optional output pointers and the original COM buffer lengths.
use super::*;

impl IMFAttributes_Impl for Activate_Impl {
    fn GetItem(&self, k: *const GUID, v: *mut PROPVARIANT) -> Result<()> {
        unsafe { self.store.GetItem(k, (!v.is_null()).then_some(v)) }
    }
    fn GetItemType(&self, k: *const GUID) -> Result<MF_ATTRIBUTE_TYPE> {
        unsafe { self.store.GetItemType(k) }
    }
    fn CompareItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<BOOL> {
        unsafe { self.store.CompareItem(k, v) }
    }
    fn Compare(&self, other: Ref<IMFAttributes>, how: MF_ATTRIBUTES_MATCH_TYPE) -> Result<BOOL> {
        unsafe { self.store.Compare(other.ok()?, how) }
    }
    fn GetUINT32(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.store.GetUINT32(k) }
    }
    fn GetUINT64(&self, k: *const GUID) -> Result<u64> {
        unsafe { self.store.GetUINT64(k) }
    }
    fn GetDouble(&self, k: *const GUID) -> Result<f64> {
        unsafe { self.store.GetDouble(k) }
    }
    fn GetGUID(&self, k: *const GUID) -> Result<GUID> {
        unsafe { self.store.GetGUID(k) }
    }
    fn GetStringLength(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.store.GetStringLength(k) }
    }
    fn GetString(&self, k: *const GUID, v: PWSTR, cap: u32, len: *mut u32) -> Result<()> {
        unsafe { (self.store.vtable().GetString)(self.store.as_raw(), k, v, cap, len).ok() }
    }
    fn GetAllocatedString(&self, k: *const GUID, v: *mut PWSTR, len: *mut u32) -> Result<()> {
        unsafe { self.store.GetAllocatedString(k, v, len) }
    }
    fn GetBlobSize(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.store.GetBlobSize(k) }
    }
    fn GetBlob(&self, k: *const GUID, v: *mut u8, cap: u32, len: *mut u32) -> Result<()> {
        unsafe { (self.store.vtable().GetBlob)(self.store.as_raw(), k, v, cap, len).ok() }
    }
    fn GetAllocatedBlob(&self, k: *const GUID, v: *mut *mut u8, len: *mut u32) -> Result<()> {
        unsafe { self.store.GetAllocatedBlob(k, v, len) }
    }
    fn GetUnknown(&self, k: *const GUID, iid: *const GUID, v: *mut *mut c_void) -> Result<()> {
        unsafe { (self.store.vtable().GetUnknown)(self.store.as_raw(), k, iid, v).ok() }
    }
    fn SetItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<()> {
        unsafe { self.store.SetItem(k, v) }
    }
    fn DeleteItem(&self, k: *const GUID) -> Result<()> {
        unsafe { self.store.DeleteItem(k) }
    }
    fn DeleteAllItems(&self) -> Result<()> {
        unsafe { self.store.DeleteAllItems() }
    }
    fn SetUINT32(&self, k: *const GUID, v: u32) -> Result<()> {
        unsafe { self.store.SetUINT32(k, v) }
    }
    fn SetUINT64(&self, k: *const GUID, v: u64) -> Result<()> {
        unsafe { self.store.SetUINT64(k, v) }
    }
    fn SetDouble(&self, k: *const GUID, v: f64) -> Result<()> {
        unsafe { self.store.SetDouble(k, v) }
    }
    fn SetGUID(&self, k: *const GUID, v: *const GUID) -> Result<()> {
        unsafe { self.store.SetGUID(k, v) }
    }
    fn SetString(&self, k: *const GUID, v: &PCWSTR) -> Result<()> {
        unsafe { self.store.SetString(k, *v) }
    }
    fn SetBlob(&self, k: *const GUID, v: *const u8, len: u32) -> Result<()> {
        unsafe { (self.store.vtable().SetBlob)(self.store.as_raw(), k, v, len).ok() }
    }
    fn SetUnknown(&self, k: *const GUID, v: Ref<IUnknown>) -> Result<()> {
        unsafe { self.store.SetUnknown(k, v.as_ref()) }
    }
    fn LockStore(&self) -> Result<()> {
        unsafe { self.store.LockStore() }
    }
    fn UnlockStore(&self) -> Result<()> {
        unsafe { self.store.UnlockStore() }
    }
    fn GetCount(&self) -> Result<u32> {
        unsafe { self.store.GetCount() }
    }
    fn GetItemByIndex(&self, i: u32, k: *mut GUID, v: *mut PROPVARIANT) -> Result<()> {
        unsafe { self.store.GetItemByIndex(i, k, (!v.is_null()).then_some(v)) }
    }
    fn CopyAllItems(&self, dest: Ref<IMFAttributes>) -> Result<()> {
        unsafe { self.store.CopyAllItems(dest.ok()?) }
    }
}
