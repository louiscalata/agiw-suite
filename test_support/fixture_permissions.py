"""Create trusted fixture directories independently of the process umask."""


def private_mkdir(path):
    """Create missing ancestors with private modes, leaving existing directories alone."""
    if path.is_dir():
        return
    private_mkdir(path.parent)
    path.mkdir(mode=0o700)
    path.chmod(0o700)
