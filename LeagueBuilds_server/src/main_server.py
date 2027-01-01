import alerts
import dynamics
import server
import threading
import sys
import os, time
from models.dynamics_db import DYNAMICS_DB
from models.statics_db import STATICS_DB
from models.builds_db import BUILDS_DB
from models.log_db import LOG_DB
import logging, os

if not os.path.exists("../../../log"):
    os.mkdir("../../../log")

# Create a custom logger
logger = logging.getLogger(__name__)
logger.setLevel(logging.DEBUG)

# Create handlers
c_handler = logging.StreamHandler()
f_handler = logging.FileHandler("../../../log/main.log")
c_handler.setLevel(logging.DEBUG)
f_handler.setLevel(logging.INFO)

# Create formatters and add it to handlers
c_format = logging.Formatter("%(asctime)s - %(name)s - %(levelname)s - T:%(thread)d/%(threadName)s - %(message)s")
f_format = logging.Formatter("%(asctime)s - %(name)s - %(levelname)s - T:%(thread)d/%(threadName)s - %(message)s")
c_handler.setFormatter(c_format)
f_handler.setFormatter(f_format)

# Add handlers to the logger
logger.addHandler(c_handler)
logger.addHandler(f_handler)


def close_db():
    DYNAMICS_DB.execute_sql("pragma wal_checkpoint;")
    DYNAMICS_DB.close()
    DYNAMICS_DB.stop()
    STATICS_DB.execute_sql("pragma wal_checkpoint;")
    STATICS_DB.close()
    STATICS_DB.stop()
    BUILDS_DB.execute_sql("pragma wal_checkpoint;")
    BUILDS_DB.close()
    BUILDS_DB.stop()
    LOG_DB.execute_sql("pragma wal_checkpoint;")
    LOG_DB.close()
    LOG_DB.stop()
    logger.info("stopped")
    while (
        not DYNAMICS_DB.is_stopped()
        or not STATICS_DB.is_stopped()
        or not BUILDS_DB.is_stopped()
        or not LOG_DB.is_stopped()
    ):
        time.sleep(1)
        logger.info("Waiting on DB")


def checkpoint_db():
    """Write the WAL files back. The databases stay open, because the API needs them."""
    for db in (DYNAMICS_DB, STATICS_DB, BUILDS_DB, LOG_DB):
        db.execute_sql("pragma wal_checkpoint(TRUNCATE);").fetchall()


def open_db():
    DYNAMICS_DB.start()
    DYNAMICS_DB.connect(reuse_if_open=True)
    STATICS_DB.start()
    STATICS_DB.connect(reuse_if_open=True)
    BUILDS_DB.start()
    BUILDS_DB.connect(reuse_if_open=True)
    LOG_DB.start()
    LOG_DB.connect(reuse_if_open=True)
    logger.info("started")
    while (
        not DYNAMICS_DB.is_connection_usable()
        or not STATICS_DB.is_connection_usable()
        or not BUILDS_DB.is_connection_usable()
        or not LOG_DB.is_connection_usable()
    ):
        time.sleep(1)
        logger.info("Waiting on DB")


def sort():
    # Runs in a thread, where an exception would end it without a trace in main.log
    try:
        import sorting, statics

        statics.update_champions()
        statics.update_items()
        statics.update_summoner()
        statics.update_maps()
        statics.update_runes()
        sorting.sort_pro()
        alerts.solved("sorting", "The builds are being updated again.")
    except Exception as exc:
        logger.exception("Sorting failed:")
        alerts.problem(
            "sorting",
            f"Sorting failed ({type(exc).__name__}), the builds are not updated. Details are in main.log.",
        )


abspath = os.path.abspath(__file__)
dname = os.path.dirname(abspath)
os.chdir(dname)

serverProcess = threading.Thread(target=server.start_server)
serverProcess.daemon = True
serverProcess.start()

alerts.start()

while True:
    try:
        start = time.time()
        alerts.cycle_started()
        open_db()
        dynamics.create_indexes()
        # Reports an invalid key, otherwise the cycle only finds no new matches
        dynamics.api_key_works()

        sortingProcess = threading.Thread(target=sort)
        sortingProcess.daemon = True
        sortingProcess.start()

        time.sleep(10)

        dynamics.clean_builds()

        while True:
            if dynamics.update_builds():
                continue
            else:
                break

        dynamics.update_matches()
        dynamics.update_summoner()

        logger.info(f"Finished dynamics in: {time.time() - start}")

        sortingProcess.join()

        dynamics.compact_db()
        checkpoint_db()
        time.sleep(60)
        logger.info(f"Finished all in: {time.time() - start}")
        alerts.solved("cycle", "The cycle finished without errors again.")
    except KeyboardInterrupt:
        close_db()
        sys.exit()
    except Exception as exc:
        logger.exception("Exception:")
        alerts.problem("cycle", f"The cycle crashed ({type(exc).__name__}) and starts again. Details are in main.log.")
        time.sleep(30)
        continue
