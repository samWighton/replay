//! Read-only indexed JPEGs. Only the manifest names files; the client
//! supplies an archive id, a source tick and two angle indices.
use anyhow::{Result, ensure};
use replay_processing::proxy::{MAX_JPEG, MAX_REPORT, Packet, Review, Selection};
use rustix::fs::{Mode, OFlags, openat};
use std::{
    fs::File,
    io::{BufRead, Read, Write},
    path::Path,
};

fn field(dir: &File, name: &str, limit: usize, bytes: &mut Vec<u8>) -> Result<()> {
    bytes.clear();
    let fd = match openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let file = File::from(fd);
    ensure!(file.metadata()?.is_file(), "expected regular review file");
    file.take(u64::try_from(limit + 1)?).read_to_end(bytes)?;
    ensure!(
        !bytes.is_empty() && bytes.len() <= limit,
        "invalid review file size"
    );
    Ok(())
}

fn manifest(dir: &File) -> Result<Review> {
    let mut bytes = Vec::new();
    field(dir, "review.json", MAX_REPORT, &mut bytes)?;
    Review::parse(&bytes)
}

fn reply(dir: &File, review: &Review, request: &str, images: [Vec<u8>; 2]) -> Result<Packet> {
    if request == "manifest" {
        return Ok(Packet {
            report: serde_json::to_vec(review)?,
            ..Packet::default()
        });
    }
    let parts: Vec<_> = request.split_ascii_whitespace().collect();
    let ["pair", id, tick, a, b] = parts.as_slice() else {
        anyhow::bail!("expected pair ID TICK LEFT RIGHT")
    };
    ensure!(*id == review.id, "review changed; reopen");
    let selection = Selection {
        tick: tick.parse()?,
        angles: [a.parse()?, b.parse()?],
    };
    review.validate(selection)?;
    let mut packet = Packet {
        report: serde_json::to_vec(&selection)?,
        images,
    };
    for (slot, i) in packet.images.iter_mut().zip(selection.angles) {
        let name = format!("{}-{}.jpg", review.angles[i], selection.tick);
        field(dir, &name, MAX_JPEG, slot)?;
        ensure!(
            slot.is_empty() || slot.starts_with(&[0xff, 0xd8]),
            "invalid review JPEG"
        );
    }
    Ok(packet)
}

pub(super) fn serve(path: &Path, input: impl BufRead, output: impl Write) -> Result<()> {
    let dir = File::open(path)?;
    let review = manifest(&dir)?;
    super::serve_stream(input, output, |s, images| reply(&dir, &review, s, images))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_replacement_cannot_relabel_a_connected_operators_pictures() -> Result<()> {
        let root = tempfile::tempdir()?;
        let current = root.path().join("current");
        let install = |id: &str, value: u8| -> Result<()> {
            std::fs::create_dir(&current)?;
            std::fs::write(
                current.join("review.json"),
                serde_json::to_vec(&serde_json::json!({
                    "id":id,"title":"Match","first":10,"end":11,"angles":["wide","tight"]
                }))?,
            )?;
            std::fs::write(current.join("wide-10.jpg"), [255, 216, value])?;
            Ok(())
        };
        install("day1", 1)?;
        let dir = File::open(&current)?;
        let archive = manifest(&dir)?;
        std::fs::rename(&current, root.path().join("previous"))?;
        install("day2", 2)?;
        let request = "pair day1 10 0 1";
        assert_eq!(
            reply(&dir, &archive, request, Default::default())?.images[0],
            [255, 216, 1]
        );
        let mut wire = vec![];
        assert!(serve(&current, &b"pair day1 10 0 1\n"[..], &mut wire).is_err());
        assert!(wire.is_empty());
        serve(&current, &b"pair day2 10 0 1\n"[..], &mut wire)?;
        assert_eq!(Packet::read(wire.as_slice())?.images[0], [255, 216, 2]);
        Ok(())
    }

    #[test]
    fn exact_pair_order_and_missing_angle_are_preserved() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        std::fs::write(
            path.join("review.json"),
            br#"{"id":"take1","title":"Test","first":3,"end":5,"angles":["a","b"]}"#,
        )?;
        std::fs::write(path.join("b-3.jpg"), [255, 216, 1])?;
        std::os::unix::fs::symlink("b-3.jpg", path.join("b-4.jpg"))?;
        let mut wire = vec![];
        serve(
            path,
            &b"manifest\npair take1 3 1 0\npair take1 3 0 1\n"[..],
            &mut wire,
        )?;
        let mut stream = wire.as_slice();
        assert_eq!(Review::parse(&Packet::read(&mut stream)?.report)?.first, 3);
        assert_eq!(
            Packet::read(&mut stream)?.images,
            [vec![255, 216, 1], vec![]]
        );
        assert_eq!(
            Packet::read(&mut stream)?.images,
            [vec![], vec![255, 216, 1]]
        );
        assert!(stream.is_empty());
        for bad in [
            "pair old 3 0 1\n",
            "pair take1 3 1 1\n",
            "pair take1 3 1 2\n",
            "pair take1 5 1 0\n",
            "pair take1 4 1 0\n",
            "stop\n",
        ] {
            assert!(serve(path, bad.as_bytes(), vec![]).is_err(), "{bad}");
        }
        Ok(())
    }
}
