pub(crate) struct Mark {
    pub pos: i32,
    pub open: bool,
    peer: i32,
    seq: usize,
    pub text: String,
}

pub(crate) fn pair(marks: &mut Vec<Mark>, off: i32, len: i32, open: String, close: String) {
    if len <= 0 {
        return;
    }
    let seq = marks.len();
    marks.push(Mark {
        pos: off,
        open: true,
        peer: off + len,
        seq,
        text: open,
    });
    marks.push(Mark {
        pos: off + len,
        open: false,
        peer: off,
        seq,
        text: close,
    });
}

pub(crate) fn order(marks: &mut [Mark]) {
    marks.sort_by(|a, b| {
        a.pos
            .cmp(&b.pos)
            .then(a.open.cmp(&b.open))
            .then(b.peer.cmp(&a.peer))
            .then_with(|| {
                if a.open {
                    a.seq.cmp(&b.seq)
                } else {
                    b.seq.cmp(&a.seq)
                }
            })
    });
}
