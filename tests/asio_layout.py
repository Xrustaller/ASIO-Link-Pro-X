"""Fixed x64 ABI and on-disk offsets used by the standalone ASIO fixtures.

Keep the test layout independent of the Rust implementation so an unintended
change to a vtable or OAS file cannot silently update both sides of a test.
"""


class Asio:
    """IUnknown occupies the first three slots of every IASIO vtable."""

    QUERY_INTERFACE = 0
    ADD_REF = 1
    RELEASE = 2
    INIT = 3
    GET_DRIVER_NAME = 4
    GET_DRIVER_VERSION = 5
    GET_ERROR_MESSAGE = 6
    START = 7
    STOP = 8
    GET_CHANNELS = 9
    GET_LATENCIES = 10
    GET_BUFFER_SIZE = 11
    CAN_SAMPLE_RATE = 12
    GET_SAMPLE_RATE = 13
    SET_SAMPLE_RATE = 14
    GET_CLOCK_SOURCES = 15
    SET_CLOCK_SOURCE = 16
    GET_SAMPLE_POSITION = 17
    GET_CHANNEL_INFO = 18
    CREATE_BUFFERS = 19
    DISPOSE_BUFFERS = 20
    CONTROL_PANEL = 21
    FUTURE = 22
    OUTPUT_READY = 23

    # ASIOError values returned by unsupported operations and invalid requests.
    INVALID_PARAMETER = -998
    INVALID_MODE = -997
    NO_CLOCK = -995


class Factory:
    CREATE_INSTANCE = 3


class Oas:
    """Five rack records, each with two square banks of signed 32-bit gains."""

    GROUPS = 5
    MAGIC = 0x404A7F
    RECORD_BYTES = 33064
    PROFILE_BYTES = GROUPS * RECORD_BYTES
    HEADER_BYTES = 16
    CHANNELS = 64
    BANK_CELLS = CHANNELS**2
    MATRIX_BYTES = 2 * BANK_CELLS * 4
    METADATA = HEADER_BYTES + MATRIX_BYTES
    DELAYS = 0x80A8

    @staticmethod
    def cell(group, bank, row, column):
        # Group IDs are one-based. All matrix coordinates are zero-based.
        record = (group - 1) * Oas.RECORD_BYTES
        index = bank * Oas.BANK_CELLS + row * Oas.CHANNELS + column
        return record + Oas.HEADER_BYTES + 4 * index


class WinMsg:
    """User32 messages used by the hidden desktop and picker fixtures."""

    CLOSE = 0x0010
    KEYDOWN = 0x0100
    COMMAND = 0x0111
    BUTTON_STATE = 0x00F0
    CLICK = 0x00F5
    COMBO_COUNT = 0x0146
    COMBO_SELECTION = 0x0147
    COMBO_TEXT = 0x0148
    COMBO_TEXT_LENGTH = 0x0149
    COMBO_SELECT = 0x014E
    # WM_COMMAND packs CBN_SELCHANGE in the high word and the control ID below it.
    SELECTION_CHANGED = 1 << 16


class Control:
    """Stable test IDs from the driver picker and the settings dialog."""

    DRIVER = 10
    LANGUAGE = 15
    WDM = 20
    LOOPER = 25
    STRICT_CLOCK = 27
    CHECK_UPDATES = 31
    NETWORK = 32
    EMBEDDED = 33
    ABOUT = 56
    UPDATE = 57
    ENGINE_INFO = 58
    EXIT = 59
    VERSION = 72
    LANGUAGE_LABEL = 85
    PICKER_PROMPT = 90
