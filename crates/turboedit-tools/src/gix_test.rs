use gix;

pub fn test_gix_status() {
    let repo = gix::open(".").unwrap();
    let mut status = repo.status(gix::progress::Discard).unwrap();
    let iter = status.index_worktree_iter().unwrap();
}
