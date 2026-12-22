def legacy_route_record(run_id, stage, started, recorded, evidence):
    """Build the complete legacy record written by the router."""
    return {
        "schemaVersion": 1,
        "runId": run_id,
        "inputSha256": "a" * 64,
        "stage": stage,
        "sequence": 1,
        "startedUnix": started,
        "checkpoint": {
            "schemaVersion": 1,
            "runId": run_id,
            "inputSha256": "a" * 64,
            "sequence": 1,
            "stage": stage,
            "recordedUnix": recorded,
            "evidence": evidence,
        },
    }
