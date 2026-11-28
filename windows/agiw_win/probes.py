"""Bounded, read-only probes for the Windows edition.

Every probe returns plain data plus a ``sources`` row and never raises into the
sampler. Network probes ignore machine proxy settings and refuse redirects, so a
lane or peer cannot turn a status read into an external fetch. Subprocesses run
with CREATE_NO_WINDOW so a windowless observer never flashes a console.
"""

from __future__ import annotations

import ctypes as ctypes
import json as json
import math as math
import os as os
import secrets as secrets
import socket as socket
import stat as stat
import subprocess as subprocess
import sys
import threading as threading
import time as time
from collections.abc import MutableMapping as _MutableMapping
from contextlib import contextmanager as contextmanager
from importlib import import_module as import_module
from pathlib import Path as Path
from types import ModuleType as _ModuleType
from typing import Any as Any
from typing import Callable as Callable
from urllib.parse import urlsplit as urlsplit

from . import buildinfo as buildinfo
from . import probes_common as _probes_common
from . import probes_gpu as _probes_gpu
from . import probes_lanes as _probes_lanes
from . import probes_machines as _probes_machines
from . import probes_memory as _probes_memory
from . import probes_peers as _probes_peers
from . import probes_publish as _probes_publish
from . import probes_status as _probes_status
from . import probes_workload as _probes_workload
from . import winsys as winsys
from .jsonutil import loads_strict as loads_strict
from .probes_common import CREATE_NO_WINDOW as CREATE_NO_WINDOW
from .probes_common import DEFAULT_SHARE_ROOT as DEFAULT_SHARE_ROOT
from .probes_common import FILE_FUTURE_SKEW as FILE_FUTURE_SKEW
from .probes_common import HTTP_MAX_BYTES as HTTP_MAX_BYTES
from .probes_common import HTTP_TIMEOUT as HTTP_TIMEOUT
from .probes_common import INVENTORY_IDS as INVENTORY_IDS
from .probes_common import IS_WINDOWS as IS_WINDOWS
from .probes_common import PEER_FUTURE_SKEW as PEER_FUTURE_SKEW
from .probes_common import Fetch as Fetch
from .probes_common import OwnerUnverified as OwnerUnverified
from .probes_common import OwnerUnverifiedError as OwnerUnverifiedError
from .probes_common import _number as _number
from .probes_common import _root as _root
from .probes_common import _source as _source
from .probes_common import _string as _string
from .probes_common import http as http
from .probes_common import http_get_json as http_get_json
from .probes_common import parse_slot_speculative as parse_slot_speculative
from .probes_common import public_id as public_id
from .probes_common import python_info as python_info
from .probes_common import read_json as read_json
from .probes_common import run_quiet as run_quiet
from .probes_common import short_host as short_host
from .probes_common import source_current as source_current
from .probes_gpu import _ADAPTER_CLASS as _ADAPTER_CLASS
from .probes_gpu import _NVIDIA_QUERY as _NVIDIA_QUERY
from .probes_gpu import ATTRIBUTION_NEGLIGIBLE_PERCENT as ATTRIBUTION_NEGLIGIBLE_PERCENT
from .probes_gpu import FULLSCREEN_REASONS as FULLSCREEN_REASONS
from .probes_gpu import HANDS_OFF_GPU_PERCENT as HANDS_OFF_GPU_PERCENT
from .probes_gpu import PAIR_KNOWN_PORTS as PAIR_KNOWN_PORTS
from .probes_gpu import PAIR_MAX_ROWS as PAIR_MAX_ROWS
from .probes_gpu import QUIET_NOTIFICATION_STATES as QUIET_NOTIFICATION_STATES
from .probes_gpu import _bind_scope as _bind_scope
from .probes_gpu import _gpu_split as _gpu_split
from .probes_gpu import _hands_off_cause as _hands_off_cause
from .probes_gpu import _hands_off_gpu_rows as _hands_off_gpu_rows
from .probes_gpu import display_adapters as display_adapters
from .probes_gpu import hands_off as hands_off
from .probes_gpu import hands_off_public as hands_off_public
from .probes_gpu import nvidia_gpus as nvidia_gpus
from .probes_gpu import nvidia_smi_path as nvidia_smi_path
from .probes_gpu import pair_component as pair_component
from .probes_gpu import pair_public as pair_public
from .probes_gpu import parse_nvidia_csv as parse_nvidia_csv
from .probes_lanes import LANE_IDS as LANE_IDS
from .probes_lanes import LANE_NO_EVIDENCE as LANE_NO_EVIDENCE
from .probes_lanes import LANE_UP as LANE_UP
from .probes_lanes import MAX_SLOTS as MAX_SLOTS
from .probes_lanes import SLOTS_TIMEOUT as SLOTS_TIMEOUT
from .probes_lanes import _apply_lane_slots as _apply_lane_slots
from .probes_lanes import _model_ids as _model_ids
from .probes_lanes import _slot as _slot
from .probes_lanes import ambiguous_lane_ids as ambiguous_lane_ids
from .probes_lanes import lane_health as lane_health
from .probes_lanes import lane_model_row as lane_model_row
from .probes_lanes import lane_specs as lane_specs
from .probes_lanes import lanes_health as lanes_health
from .probes_lanes import live_decode_rate as live_decode_rate
from .probes_lanes import mark_foreign_lanes as mark_foreign_lanes
from .probes_lanes import probe_lane as probe_lane
from .probes_lanes import unconfigured_lane as unconfigured_lane
from .probes_machines import LOCAL_ROW_FRESH_SECONDS as LOCAL_ROW_FRESH_SECONDS
from .probes_machines import MACHINE_LABELS as MACHINE_LABELS
from .probes_machines import MACHINE_REASONS as MACHINE_REASONS
from .probes_machines import RELAYER_LABELS as RELAYER_LABELS
from .probes_machines import _age_words as _age_words
from .probes_machines import _iso_utc as _iso_utc
from .probes_machines import _machine_platform as _machine_platform
from .probes_machines import _missing_machine as _missing_machine
from .probes_machines import _peer_machine as _peer_machine
from .probes_machines import _shared_row_fields as _shared_row_fields
from .probes_machines import machine_rows as machine_rows
from .probes_memory import LANE_SERVER_LABEL as LANE_SERVER_LABEL
from .probes_memory import MEMORY_LEVELS as MEMORY_LEVELS
from .probes_memory import PAIR_LABEL as PAIR_LABEL
from .probes_memory import SERVER_EXECUTABLES as SERVER_EXECUTABLES
from .probes_memory import _memory_status as _memory_status
from .probes_memory import _MemoryStatusEx as _MemoryStatusEx
from .probes_memory import _ProcessMemoryCounters as _ProcessMemoryCounters
from .probes_memory import group_processes as group_processes
from .probes_memory import image_owner as image_owner
from .probes_memory import lane_server_pids as lane_server_pids
from .probes_memory import memory_block as memory_block
from .probes_memory import memory_level as memory_level
from .probes_memory import top_processes as top_processes
from .probes_peers import PEER_DIR as PEER_DIR
from .probes_peers import PEER_FRESH_SECONDS as PEER_FRESH_SECONDS
from .probes_peers import PEER_HOST as PEER_HOST
from .probes_peers import PEER_LINK_MAX_BYTES as PEER_LINK_MAX_BYTES
from .probes_peers import PEER_LINK_MAX_ROWS as PEER_LINK_MAX_ROWS
from .probes_peers import PEER_LINK_STATES as PEER_LINK_STATES
from .probes_peers import PEER_LINK_STATUS_FILE_NAME as PEER_LINK_STATUS_FILE_NAME
from .probes_peers import PEER_LINK_UUID as PEER_LINK_UUID
from .probes_peers import PEER_MAX_BYTES as PEER_MAX_BYTES
from .probes_peers import PEER_MAX_FILES as PEER_MAX_FILES
from .probes_peers import PEER_SCAN_LIMIT as PEER_SCAN_LIMIT
from .probes_peers import RELAYED_PLATFORMS as RELAYED_PLATFORMS
from .probes_peers import _legacy_mac_status as _legacy_mac_status
from .probes_peers import _peer_link_age as _peer_link_age
from .probes_peers import _peer_link_opened_path as _peer_link_opened_path
from .probes_peers import _peer_link_status as _peer_link_status
from .probes_peers import _peer_models as _peer_models
from .probes_peers import _peer_presence_summary as _peer_presence_summary
from .probes_peers import _peer_report_entries as _peer_report_entries
from .probes_peers import _read_peer_link_file as _read_peer_link_file
from .probes_peers import _validate_peer as _validate_peer
from .probes_peers import configured_mac_identity as configured_mac_identity
from .probes_peers import configured_mac_name as configured_mac_name
from .probes_peers import dt as dt
from .probes_peers import host_id as host_id
from .probes_peers import peer_dir as peer_dir
from .probes_peers import peer_link_status_doc as peer_link_status_doc
from .probes_peers import peer_link_status_path as peer_link_status_path
from .probes_peers import peer_presence as peer_presence
from .probes_peers import read_peer_link as read_peer_link
from .probes_peers import read_peers as read_peers
from .probes_publish import _DARWIN_DIRECTORY_SYMLINKS as _DARWIN_DIRECTORY_SYMLINKS
from .probes_publish import _AttributeTagInfo as _AttributeTagInfo
from .probes_publish import _handle_is_reparse as _handle_is_reparse
from .probes_publish import _IoStatusBlock as _IoStatusBlock
from .probes_publish import _locked_posix_publish_parent as _locked_posix_publish_parent
from .probes_publish import _locked_publish_parent as _locked_publish_parent
from .probes_publish import _nt_create_relative as _nt_create_relative
from .probes_publish import _nt_error as _nt_error
from .probes_publish import _nt_replace_relative as _nt_replace_relative
from .probes_publish import _ObjectAttributes as _ObjectAttributes
from .probes_publish import _platform_directory_symlink as _platform_directory_symlink
from .probes_publish import _publish_anchor as _publish_anchor
from .probes_publish import _UnicodeString as _UnicodeString
from .probes_publish import is_link_or_junction as is_link_or_junction
from .probes_publish import write_json_atomic as write_json_atomic
from .probes_status import MACHINE_REASON_CODES as MACHINE_REASON_CODES
from .probes_status import STATUS_FILE_NAME as STATUS_FILE_NAME
from .probes_status import STATUS_LOADED_STATES as STATUS_LOADED_STATES
from .probes_status import STATUS_MAX_BYTES as STATUS_MAX_BYTES
from .probes_status import _pc_status_components as _pc_status_components
from .probes_status import _snapshot_invalid_lanes as _snapshot_invalid_lanes
from .probes_status import _snapshot_lane_evidence as _snapshot_lane_evidence
from .probes_status import _snapshot_machine_evidence as _snapshot_machine_evidence
from .probes_status import _snapshot_optional_evidence as _snapshot_optional_evidence
from .probes_status import enforce_snapshot_evidence as enforce_snapshot_evidence
from .probes_status import pc_status as pc_status
from .probes_status import validate_status as validate_status
from .probes_workload import CODEMODE_MANIFEST_MAX as CODEMODE_MANIFEST_MAX
from .probes_workload import CODEMODE_RUNS_MAX as CODEMODE_RUNS_MAX
from .probes_workload import QUEUE_MAX_ENTRIES as QUEUE_MAX_ENTRIES
from .probes_workload import STALE_CLAIM_SECONDS as STALE_CLAIM_SECONDS
from .probes_workload import STALE_PENDING_SECONDS as STALE_PENDING_SECONDS
from .probes_workload import _codemode_run_paths as _codemode_run_paths
from .probes_workload import _queue_state_entries as _queue_state_entries
from .probes_workload import _route_queue_projection as _route_queue_projection
from .probes_workload import codemode_jobs as codemode_jobs
from .probes_workload import nisi_component as nisi_component
from .probes_workload import route_queue as route_queue
from .probes_workload import share_health as share_health


class _ProbeNamespace(_MutableMapping):
    def __init__(self, namespace, bindings):
        self._data = namespace
        self._bindings = bindings

    def __getitem__(self, name):
        return self._data[name]

    def __setitem__(self, name, value):
        self._data[name] = value
        for module in self._bindings.get(name, ()):
            module.__dict__[name] = value

    def __delitem__(self, name):
        del self._data[name]
        for module in self._bindings.get(name, ()):
            module.__dict__.pop(name, None)

    def __iter__(self):
        return self._data.__iter__()

    def __len__(self):
        return self._data.__len__()

    def copy(self):
        return self._data.copy()


class _ProbeModule(_ModuleType):
    """Keep replacements on the original probe namespace visible to moved functions."""

    _set_module_attribute = _ModuleType.__setattr__
    _del_module_attribute = _ModuleType.__delattr__

    @property
    def __dict__(self):
        return self._namespace

    def __dir__(self):
        return self._namespace.keys()

    def __setattr__(self, name, value):
        if name in self._namespace._bindings:
            self._namespace[name] = value
        else:
            self._set_module_attribute(name, value)

    def __delattr__(self, name):
        if name in self._namespace._bindings and name in self._namespace:
            del self._namespace[name]
        else:
            self._del_module_attribute(name)


_probe_bindings: dict[str, list[_ModuleType]] = {}
for _implementation in (
    _probes_common,
    _probes_lanes,
    _probes_memory,
    _probes_gpu,
    _probes_workload,
    _probes_status,
    _probes_publish,
    _probes_peers,
    _probes_machines,
):
    for _name in vars(_implementation).keys() & globals().keys():
        if not _name.startswith("__"):
            _probe_bindings.setdefault(_name, []).append(_implementation)

_ProbeModule._namespace = _ProbeNamespace(globals(), _probe_bindings)
sys.modules[__name__].__class__ = _ProbeModule
