"""Type aliases shared by the websocket and remote access APIs."""

from __future__ import annotations

from collections.abc import Callable
from typing import TypeAlias, Union

from ._foxglove_py import ParameterValue, ServiceRequest

ServiceHandler: TypeAlias = Callable[[ServiceRequest], bytes]
AnyParameterValue: TypeAlias = Union[
    ParameterValue.Integer,
    ParameterValue.Bool,
    ParameterValue.Float64,
    ParameterValue.String,
    ParameterValue.Array,
    ParameterValue.Dict,
]
AnyInnerParameterValue: TypeAlias = Union[
    AnyParameterValue,
    bool,
    int,
    float,
    str,
    "list[AnyInnerParameterValue]",
    "dict[str, AnyInnerParameterValue]",
]
AnyNativeParameterValue: TypeAlias = Union[
    AnyInnerParameterValue,
    bytes,
]
AssetHandler: TypeAlias = "Callable[[str], bytes | None]"
