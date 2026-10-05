"""Read ComfyUI's tEXt/iTXt chunks straight off the PNG. The index only keeps the
flattened parameters string; the node graph that produced it lives in the file."""
import struct, zlib, json, io

def chunks(path):
    with open(path, "rb") as fh:
        assert fh.read(8) == b"\x89PNG\r\n\x1a\n", "not a png"
        while True:
            head = fh.read(8)
            if len(head) < 8:
                return
            length, kind = struct.unpack(">I4s", head)
            if kind in (b"IDAT", b"IEND"):
                return
            if kind in (b"tEXt", b"iTXt", b"zTXt"):
                yield kind.decode("latin1"), fh.read(length)
            else:
                fh.seek(length, 1)
            fh.seek(4, 1)  # crc

def text_chunks(path):
    out = {}
    for kind, data in chunks(path):
        if kind == "tEXt":
            k, _, v = data.partition(b"\x00")
            out[k.decode("latin1")] = v.decode("utf-8", "replace")
        elif kind == "iTXt":
            k, _, rest = data.partition(b"\x00")
            comp = rest[1:2]
            body = rest[3:].split(b"\x00", 2)[-1]
            if comp == b"\x01":
                body = zlib.decompress(body)
            out[k.decode("latin1")] = body.decode("utf-8", "replace")
        elif kind == "zTXt":
            k, _, rest = data.partition(b"\x00")
            out[k.decode("latin1")] = zlib.decompress(rest[1:]).decode("utf-8", "replace")
    return out


# --- WebP -------------------------------------------------------------------
# Half of the screened pool was converted to WebP. ComfyUI keeps the graph there
# too, as TIFF tags inside the RIFF EXIF chunk: 0x010f holds the API prompt,
# 0x010e the editor workflow, each behind a "Prompt:"/"Workflow:" label.
_TIFF_TAGS = {0x010F: "prompt", 0x010E: "workflow"}


def _riff_chunks(fh):
    fh.seek(12)
    while True:
        head = fh.read(8)
        if len(head) < 8:
            return
        fourcc, size = head[:4], struct.unpack("<I", head[4:])[0]
        if fourcc == b"EXIF":
            yield fourcc, fh.read(size)
        else:
            fh.seek(size, 1)
        fh.seek(size & 1, 1)


def _exif_text(blob):
    if blob[:6] == b"Exif\x00\x00":
        blob = blob[6:]
    if blob[:2] not in (b"MM", b"II"):
        return {}
    end = ">" if blob[:2] == b"MM" else "<"
    ifd = struct.unpack(end + "I", blob[4:8])[0]
    count = struct.unpack(end + "H", blob[ifd:ifd + 2])[0]
    out = {}
    for i in range(count):
        e = ifd + 2 + i * 12
        tag, typ, n = struct.unpack(end + "HHI", blob[e:e + 8])
        if tag not in _TIFF_TAGS or typ != 2:
            continue
        ptr = struct.unpack(end + "I", blob[e + 8:e + 12])[0] if n > 4 else e + 8
        raw = blob[ptr:ptr + n].rstrip(b"\x00").decode("utf-8", "replace")
        # Values may carry a "Prompt:"/"Workflow:" label before the JSON body.
        brace = raw.find("{")
        out[_TIFF_TAGS[tag]] = raw[brace:] if brace != -1 else raw.strip()
    return out


def webp_text(path):
    with open(path, "rb") as fh:
        header = fh.read(12)
        if header[:4] != b"RIFF" or header[8:12] != b"WEBP":
            return {}
        for _, body in _riff_chunks(fh):
            return _exif_text(body)
    return {}


def read_meta(path):
    """Graph chunks for a PNG or WebP, whichever this file is."""
    with open(path, "rb") as fh:
        magic = fh.read(4)
    if magic == b"\x89PNG":
        return text_chunks(path)
    if magic == b"RIFF":
        return webp_text(path)
    return {}
