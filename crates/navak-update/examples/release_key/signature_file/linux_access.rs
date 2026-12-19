//! Access metadata of an existing detached signature on Linux.
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt as _;

use rustix::fs::{
    Gid, Uid, XattrFlags, fchown, fgetxattr, fgetxattr_query, fremovexattr, fsetxattr,
};
use rustix::io::Errno;

const ACL: &str = "system.posix_acl_access";

fn acl(file: &File) -> io::Result<Option<Vec<u8>>> {
    let length = match fgetxattr_query(file, ACL) {
        Ok(length) => length,
        Err(Errno::NODATA | Errno::OPNOTSUPP) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = vec![0; length];
    let read = fgetxattr(file, ACL, &mut bytes)?;
    bytes.truncate(read);
    Ok(Some(bytes))
}

pub(super) fn preserve(source: &File, staged: &File) -> io::Result<()> {
    let original = source.metadata()?;
    let target = staged.metadata()?;
    let access = acl(source)?;
    let owner = (original.uid() != target.uid()).then(|| Uid::from_raw(original.uid()));
    let group = (original.gid() != target.gid()).then(|| Gid::from_raw(original.gid()));
    if owner.is_some() || group.is_some() {
        fchown(staged, owner, group)?;
    }
    match &access {
        Some(bytes) => fsetxattr(staged, ACL, bytes, XattrFlags::empty())?,
        None => match fremovexattr(staged, ACL) {
            Ok(()) | Err(Errno::NODATA | Errno::OPNOTSUPP) => {}
            Err(error) => return Err(error.into()),
        },
    }
    // chown and writes can clear set-ID bits. Restore the mode after both.
    staged.set_permissions(original.permissions())?;
    let actual = staged.metadata()?;
    if (actual.uid(), actual.gid(), actual.mode())
        != (original.uid(), original.gid(), original.mode())
        || acl(staged)? != access
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "cannot preserve access to the existing signature",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn fixture_acl() -> Vec<u8> {
        // Linux uapi/linux/posix_acl_xattr.h: owner, one named user, group, mask, others.
        let mut bytes = 2u32.to_le_bytes().to_vec();
        for (tag, access, id) in [
            (1u16, 6u16, u32::MAX),
            (2, 4, 14721),
            (4, 0, u32::MAX),
            (16, 4, u32::MAX),
            (32, 0, u32::MAX),
        ] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(access.to_le_bytes());
            bytes.extend(id.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn rotation_preserves_access_and_clears_an_unwanted_inherited_acl() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("manifest");
        let signature = dir.path().join("manifest.minisig");
        std::fs::write(&manifest, b"input").unwrap();
        std::fs::write(&signature, b"old").unwrap();
        let open = File::open(&signature).unwrap();
        let bytes = fixture_acl();
        match fsetxattr(&open, ACL, &bytes, XattrFlags::empty()) {
            Err(Errno::OPNOTSUPP) => return,
            result => result.unwrap(),
        }
        let before = open.metadata().unwrap();
        super::super::publish(
            &super::super::Input::open(&manifest).unwrap(),
            &signature,
            None,
            b"first",
        )
        .unwrap();
        let current = File::open(&signature).unwrap();
        let after = current.metadata().unwrap();
        assert_eq!(
            (after.uid(), after.gid(), after.mode()),
            (before.uid(), before.gid(), before.mode())
        );
        assert_eq!(acl(&current).unwrap().as_deref(), Some(bytes.as_slice()));
        assert_eq!(std::fs::read(&signature).unwrap(), b"first");
        let directory = File::open(dir.path()).unwrap();
        fsetxattr(
            directory,
            "system.posix_acl_default",
            &bytes,
            XattrFlags::empty(),
        )
        .unwrap();
        fremovexattr(&current, ACL).unwrap();
        current
            .set_permissions(std::fs::Permissions::from_mode(0o660))
            .unwrap();
        super::super::publish(
            &super::super::Input::open(&manifest).unwrap(),
            &signature,
            None,
            b"second",
        )
        .unwrap();
        let final_file = File::open(&signature).unwrap();
        assert_eq!(acl(&final_file).unwrap(), None);
        assert_eq!(final_file.metadata().unwrap().mode() & 0o7777, 0o660);
        assert_eq!(std::fs::read(&signature).unwrap(), b"second");
    }
}
