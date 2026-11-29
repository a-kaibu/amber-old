import re


GO_ABI = {"bool", "int", "int64", "uint64"}
IMPORT_PATH = re.compile(r"[A-Za-z0-9][A-Za-z0-9._~\-]*(/[A-Za-z0-9][A-Za-z0-9._~\-]*)*\Z")


def integer_bounds(abi, *, input_position):
    if abi == "uint64":
        return 0, 2**64 - 1
    if abi == "int" and input_position:
        return -(2**31), 2**31 - 1
    return -(2**63), 2**63 - 1


def valid_abi_value(abi, value, *, input_position):
    if abi == "bool":
        return type(value) is bool
    minimum, maximum = integer_bounds(abi, input_position=input_position)
    return type(value) is int and minimum <= value <= maximum
