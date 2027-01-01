"""Messages to a Discord channel when something is wrong with the server.

The webhook address is a secret: it is read from a file outside the repository
and must never be logged. Without that file nothing is sent.
"""
import json, logging, os, shutil, threading, time
import urllib.request

logger = logging.getLogger(__name__)

WEBHOOK_FILE = os.environ.get(
    "LEAGUEBUILDS_WEBHOOK_FILE", os.path.expanduser("~/deploy/webhook-url")
)
# Hours until a cycle counts as stuck
MAX_CYCLE_HOURS = float(os.environ.get("LEAGUEBUILDS_MAX_CYCLE_HOURS", 12))
MAX_DISK_PERCENT = float(os.environ.get("LEAGUEBUILDS_MAX_DISK_PERCENT", 90))
CHECK_SECONDS = 300

_open = set()
_lock = threading.Lock()
_cycle_start = time.monotonic()


def send(text):
    """Never raises, the server must not stop because of a message."""
    try:
        if not os.path.exists(WEBHOOK_FILE):
            return False
        with open(WEBHOOK_FILE, encoding="utf-8") as file:
            url = file.read().strip()
        # The address that GitHub uses ends with /github and only takes GitHub's format
        url = url.rstrip("/").removesuffix("/github")
        data = json.dumps(
            {"username": "LeagueBuilds server", "content": text[:1900], "allowed_mentions": {"parse": []}}
        ).encode()
        request = urllib.request.Request(
            url,
            data=data,
            headers={"Content-Type": "application/json", "User-Agent": "LeagueBuilds-server/1.0"},
        )
        with urllib.request.urlopen(request, timeout=10):
            return True
    except Exception as exc:
        # Only the type: the text of the error can contain the address
        logger.error(f"Could not send the alert: {type(exc).__name__}")
        return False


def problem(key, text):
    """Reports a problem once, until solved() is called for it."""
    with _lock:
        if key in _open:
            return
        _open.add(key)
    send(f"\u26a0\ufe0f {text}")


def solved(key, text):
    with _lock:
        if key not in _open:
            return
        _open.discard(key)
    send(f"\u2705 {text}")


def cycle_started():
    global _cycle_start
    _cycle_start = time.monotonic()


def check():
    if time.monotonic() - _cycle_start > MAX_CYCLE_HOURS * 3600:
        problem("slow", f"The current cycle has been running for more than {MAX_CYCLE_HOURS:g} hours.")
    else:
        solved("slow", "A new cycle has started.")

    disk = shutil.disk_usage(os.path.dirname(os.path.abspath(__file__)))
    percent = 100 * disk.used / (disk.used + disk.free)
    if percent > MAX_DISK_PERCENT:
        problem("disk", f"The disk is {percent:.0f} % full, {disk.free / 1e9:.1f} GB are left.")
    elif percent < MAX_DISK_PERCENT - 3:
        solved("disk", f"The disk has enough space again, {disk.free / 1e9:.1f} GB are free.")


def watch():
    """Runs in its own thread, so that it also notices when the main loop is stuck."""
    while True:
        try:
            check()
        except Exception:
            logger.exception("Alert check failed")
        time.sleep(CHECK_SECONDS)


def start():
    threading.Thread(target=watch, name="alerts", daemon=True).start()
