def dataset_call(name, args):
    import builtins
    from unittest.mock import patch

    if name == "_fingerprint":
        return e._fingerprint(Path(args[0]).lstat())
    if name == "_dataset_source":
        source, identity = e._dataset_source(*args)
        return [str(source), identity]
    if name == "_read_dataset":
        return e._read_dataset(Path(args[0]), tuple(args[1]))
    if name == "_dataset_failure":
        kind = e.ValidationError if args[0] == "ValidationError" else getattr(builtins, args[0])
        return e._dataset_failure(kind(args[1]))
    if name == "_configured_view":
        for _ in range(100):
            view, ids = e._configured_view(*args)
            if not view["dataset"]["pending"]:
                return [view, sorted(ids)]
        raise AssertionError("configured view did not settle")
    if name == "status":
        data, directory = args
        with patch.dict(os.environ):
            if directory is None:
                os.environ.pop("AGIW_ECI_TUNING_DATASET_DIR", None)
            else:
                os.environ["AGIW_ECI_TUNING_DATASET_DIR"] = directory
            for _ in range(100):
                result = e.status(data)
                if not result["dataset"]["pending"]:
                    return result
            raise AssertionError("status did not settle")
    return getattr(e, name)(*args)
