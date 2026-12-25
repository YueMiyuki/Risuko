use super::*;

#[test]
fn mount_id_from_mountinfo_distinguishes_bind_mounts_and_handles_non_utf8_bytes() {
    let mut mountinfo = Vec::new();
    mountinfo.extend_from_slice(
        b"25 1 259:2 / / rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
81 25 259:2 /var/data /mnt/dest/bind\\040dir rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
95 25 259:2 /var/other /mnt/dest/bind\\040dir rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
108 25 259:2 /var/raw /mnt/dest/raw-",
    );
    mountinfo.push(0xFF);
    mountinfo.extend_from_slice(b"-mount rw,relatime - ext4 /dev/nvme0n1p2 rw\n");

    let root_entry = mount_info_from_mountinfo_bytes(&mountinfo, b"/mnt/dest/file.bin").unwrap();
    assert_eq!(root_entry.mount_id, 25);
    assert_eq!(root_entry.mount_root, b"/");
    assert_eq!(root_entry.mount_point, b"/");

    let bind_entry =
        mount_info_from_mountinfo_bytes(&mountinfo, b"/mnt/dest/bind dir/sub/file.bin").unwrap();
    assert_eq!(bind_entry.mount_id, 95);
    assert_eq!(bind_entry.mount_root, b"/var/other");
    assert_eq!(bind_entry.mount_point, b"/mnt/dest/bind dir");
    assert_eq!(
        mount_info_by_id(&mountinfo, 81).unwrap().mount_root,
        b"/var/data"
    );

    assert_eq!(
        mount_info_from_mountinfo_bytes(&mountinfo, b"/mnt/dest/bind dir2/file.bin")
            .unwrap()
            .mount_id,
        25
    );
    let mut non_utf8_target = b"/mnt/dest/raw-".to_vec();
    non_utf8_target.push(0xFF);
    non_utf8_target.extend_from_slice(b"-mount/file.bin");
    let raw_entry = mount_info_from_mountinfo_bytes(&mountinfo, &non_utf8_target).unwrap();
    assert_eq!(raw_entry.mount_id, 108);
    assert_eq!(raw_entry.mount_root, b"/var/raw");

    let overmounted = b"\
25 1 259:2 / / rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
50 25 259:2 /var/hidden /mnt/a/b rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
60 25 259:2 /var/over /mnt/a rw,relatime - ext4 /dev/nvme0n1p2 rw\n";
    let visible = mount_info_from_mountinfo_bytes(overmounted, b"/mnt/a/b/file.bin").unwrap();
    assert_eq!(visible.mount_id, 60);
    assert_eq!(visible.mount_root, b"/var/over");
    assert_eq!(visible.mount_point, b"/mnt/a");

    let stacked_overmount = b"\
1 1 259:2 / / rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
40 1 259:2 /var/a /mnt/a rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
50 40 259:2 /var/b /mnt/a/b rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
60 40 259:2 /var/top /mnt/a rw,relatime - ext4 /dev/nvme0n1p2 rw\n";
    let top = mount_info_from_mountinfo_bytes(stacked_overmount, b"/mnt/a/b/file.bin").unwrap();
    assert_eq!(top.mount_id, 60);
    assert_eq!(top.mount_root, b"/var/top");
}
