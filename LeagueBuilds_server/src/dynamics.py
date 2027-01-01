from riotwatcher import LolWatcher, ApiError, RiotWatcher
from models.dynamics_db import DYNAMICS_DB, SUMMONER, MATCHES, BUILDS, ARAM, TIMELINES, SKIPPED
import json, shutil, time, timeline, threading, queue
import alerts
import api_key
from peewee import chunked
import logging, os
from statics import get_patch, patch_number, previous_patch

if not os.path.exists("../../../log"):
    os.mkdir("../../../log")

# Create a custom logger
logger = logging.getLogger(__name__)
logger.setLevel(logging.DEBUG)

# Create handlers
c_handler = logging.StreamHandler()
f_handler = logging.FileHandler("../../../log/dynamics.log")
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


# Matches are used for this long (seconds)
MAX_MATCH_AGE = 1250000


def wait_for_rate_limit(err):
    try:
        seconds = int(err.response.headers.get("Retry-After", 60))
    except (TypeError, ValueError):
        seconds = 60
    logger.warning(f"We should retry in {seconds} seconds.")
    time.sleep(seconds + 1)


def api_key_works():
    """Riot answers 403 for a blocked match, but also for everything if the key is invalid."""
    try:
        LolWatcher(api_key.api_key, timeout=30).lol_status_v4.platform_data("euw1")
        alerts.solved("key", "The Riot API key works again.")
        return True
    except Exception as e:
        # Other errors (timeout, 5xx) say nothing about the key
        if isinstance(e, ApiError) and e.response.status_code in (401, 403):
            alerts.problem("key", "Riot rejects the API key, no new matches are loaded.")
        logger.error(f"API key check failed: {e}")
        return False


def create_indexes():
    """Not done by the models: the first time takes minutes, and the API must not wait for it."""
    for table in ("builds", "aram"):
        DYNAMICS_DB.execute_sql(
            f"CREATE INDEX IF NOT EXISTS {table}_patch_time ON {table} (patch, gameEndTimestamp)"
        ).fetchall()


def clean_builds():
    logger.info("Clean Builds")
    patch = get_patch()
    logger.info("Patch: " + patch)
    oldest = int((time.time() - MAX_MATCH_AGE) * 1000)

    for table in (BUILDS, ARAM):
        patches = [row.patch for row in table.select(table.patch).distinct()]
        # The previous patch fills up builds that have too few games on the current one
        keep = (patch, previous_patch(patches, patch))
        for p in patches:
            outdated = table.patch == p
            if p in keep:
                outdated &= table.gameEndTimestamp < oldest
            table.delete().where(outdated).execute()

    TIMELINES.delete().where(TIMELINES.gameEndTimestamp < oldest).execute()
    # Riot does not list matches anymore that are older than this
    SKIPPED.delete().where(SKIPPED.time < time.time() - MAX_MATCH_AGE - 86400).execute()
    logger.info("Builds cleaned")


def compact_db():
    """Give unused space in the database file back, if it is worth it."""
    def pragma(name):
        return DYNAMICS_DB.execute_sql(f"select * from pragma_{name}").fetchone()[0]

    try:
        page_size = pragma("page_size")
        total = pragma("page_count") * page_size
        unused = pragma("freelist_count") * page_size
        if unused < 1e9 or unused < total * 0.4:
            return
        # The remaining data is written to a temporary file and to the WAL file
        if shutil.disk_usage("../DB").free < (total - unused) * 3:
            logger.warning("Not enough free disk space to compact the database")
            return

        start = time.time()
        logger.info(f"Compact database: {unused / 1e9:.1f} of {total / 1e9:.1f} GB are unused")
        DYNAMICS_DB.execute_sql("VACUUM").fetchall()
        logger.info(f"Database compacted in: {time.time() - start}")
    except Exception as e:
        logger.error(f"Failed to compact the database: {e}")


def update_summoner():
    lol_watcher = LolWatcher(api_key.api_key, timeout=30)
    riot_watcher = RiotWatcher(api_key.api_key, timeout=30)

    logger.info("Update Summoner")

    my_region = "euw1"

    queue = "RANKED_SOLO_5x5"

    retries = 5
    success = False

    for i in range(retries):
        try:
            challenger = lol_watcher.league.challenger_by_queue(my_region, queue)
            grandmaster = lol_watcher.league.grandmaster_by_queue(my_region, queue)
            master = lol_watcher.league.masters_by_queue(my_region, queue)
            success = True
            break
        except ApiError as err:
            if err.response.status_code == 429:
                wait_for_rate_limit(err)
            elif err.response.status_code == 404:
                logger.error("Summoner with that ridiculous name not found.")
            else:
                logger.debug(err)
                logger.error(err)
        except Exception as e:
            logger.error(e)

    if not success:
        logger.error("Failed to fetch summoner data")
        return

    data = challenger["entries"] + grandmaster["entries"] + master["entries"]
    i = 0

    summoner = []

    logger.info(f"Total Summoners to check: {len(data)}")

    for item in data:
        logger.debug(f"Summoner data: {item}")
        if not SUMMONER.get_or_none(SUMMONER.puuid == item["puuid"]):
            retries = 5
            tries = 0
            success = False

            for tries in range(retries):
                try:
                    summ = riot_watcher.account.by_puuid("EUROPE", item["puuid"])
                    success = True
                    break
                except ApiError as err:
                    if err.response.status_code == 429:
                        wait_for_rate_limit(err)
                    elif err.response.status_code == 404:
                        logger.error("Summoner with that ridiculous name not found.")
                    else:
                        logger.debug(err)
                        logger.error(err)
                    continue
                except Exception as e:
                    logger.error(e)

            if not success:
                logger.error(f"Failed to fetch summoner {item['puuid']}")
                continue

            summoner.append(
                {
                    "summonerId": item["puuid"],
                    "summonerName": summ["gameName"]+"#"+summ["tagLine"],
                    "puuid": item["puuid"],
                }
            )

            logger.info(f'Summoner {str(i)}: {summ["gameName"]+"#"+summ["tagLine"]}')
        i += 1

        if len(summoner) >= 1000:
            for batch in chunked(summoner, 100):
                SUMMONER.insert_many(batch).on_conflict_replace().execute()
            summoner = []

    for batch in chunked(summoner, 100):
        SUMMONER.insert_many(batch).on_conflict_replace().execute()


def update_matches():
    lol_watcher = LolWatcher(api_key.api_key, timeout=30)
    logger.info("Update Matches")

    my_region = "europe"

    summoners = SUMMONER.select()

    i = 0
    j = 0

    matches_list = []

    for summoner in summoners:
        retries = 5
        tries = 0
        success = False
        for tries in range(retries):
            try:
                matches = lol_watcher.match.matchlist_by_puuid(
                    region=my_region, puuid=summoner.puuid, count=10, start=0
                , start_time=int(time.time() - MAX_MATCH_AGE))
                success = True
                break
            except ApiError as err:
                if err.response.status_code == 429:
                    wait_for_rate_limit(err)
                elif err.response.status_code == 404:
                    logger.error("Summoner with that ridiculous name not found.")
                else:
                    logger.debug(err)
                    logger.warning(err)
                continue
            except Exception as e:
                logger.error(e)

        if not success:
            logger.error(f"Failed to fetch matches for summoner {summoner.summonerName}")
            continue

        logger.info(f'Summoner {str(j)}: {summoner.summonerName}')

        if(len(matches) <= 0):
            logger.warning(f'Removed: {summoner.summonerName}')
            SUMMONER.delete().where(SUMMONER.puuid == summoner.puuid).execute()
            continue

        for match in matches:
            # A finished match is in only one of the two tables
            if (
                not BUILDS.get_or_none(BUILDS.matchId == match)
                and not ARAM.get_or_none(ARAM.matchId == match)
                and not SKIPPED.get_or_none(SKIPPED.matchId == match)
            ):
                matches_list.append(
                    {
                        "matchId": match,
                    }
                )

                logger.info(f"Match {str(i)}: {match}")
                i += 1

        j += 1

        if len(matches_list) >= 1000:
            for batch in chunked(matches_list, 100):
                MATCHES.insert_many(batch).on_conflict_replace().execute()
            matches_list = []

    for batch in chunked(matches_list, 100):
        MATCHES.insert_many(batch).on_conflict_replace().execute()


class Round:
    """What the workers found out about the matches of one update_builds() round"""

    def __init__(self):
        self.builds = []
        self.aram = []
        self.timelines = []
        self.stored = []  # finished, in builds or aram
        self.skip = []  # never needed, not downloaded again
        self.drop = []  # not usable now, can be found again later
        self.forbidden = []  # 403, see api_key_works()


def update_builds():
    logger.info("Update Builds")

    matches = MATCHES.select()

    logger.info(f"Match count:\t{len(matches)}")

    logger.info("Fetched IDs")

    q = queue.Queue(maxsize=1000)
    num_threads = min(20, len(matches))

    repeat = False

    for match in matches:
        try:
            q.put((match.matchId,), block=False)
        except queue.Full:
            repeat = True
            break

    result = Round()

    workers = []
    for i in range(num_threads):
        worker = threading.Thread(target=build_worker, args=[q, result])
        worker.daemon = True
        worker.start()
        workers.append(worker)

    logger.info("Workers started")

    # Wait for the workers themselves: if they all end early, the next round goes on
    # and the matches that are left stay in the database.
    seconds = 0
    while any(worker.is_alive() for worker in workers):
        time.sleep(1)
        seconds += 1
        if seconds % 30 == 0:
            logger.debug(f"Unfinished Tasks: {q.qsize()}")

    if not q.empty():
        logger.error(f"Workers ended with {q.qsize()} matches left")

    if result.forbidden:
        if api_key_works():
            # Only these matches are blocked, trying again would not help
            result.skip.extend(result.forbidden)
        else:
            logger.error(f"API key was not confirmed, keeping {len(result.forbidden)} matches")
            # Another round right now would fail the same way
            repeat = False

    for batch in chunked(result.builds, 100):
        BUILDS.insert_many(batch).on_conflict_replace().execute()

    for batch in chunked(result.aram, 100):
        ARAM.insert_many(batch).on_conflict_replace().execute()

    for batch in chunked(result.timelines, 100):
        TIMELINES.insert_many(batch).on_conflict_replace().execute()

    skipped = [{"matchId": match, "time": int(time.time())} for match in result.skip]
    for batch in chunked(skipped, 100):
        SKIPPED.insert_many(batch).on_conflict_replace().execute()

    # Last, so that no match is lost if the server is stopped in between
    MATCHES.delete().where(
        MATCHES.matchId << (result.stored + result.skip + result.drop)
    ).execute()

    logger.info("Matches deleted")

    return repeat


def build_worker(q, result):
    lol_watcher = LolWatcher(api_key.api_key, timeout=30)
    while True:
        try:
            match_id = q.get_nowait()[0]
        except queue.Empty:
            return

        try:
            process_match(lol_watcher, match_id, result)
        except (KeyError, IndexError, TypeError):
            # Match data is incomplete, trying again would not help
            logger.exception(f"Unusable data in match {match_id}")
            result.skip.append(match_id)
        except Exception:
            # The match stays in the database and is tried again later
            logger.exception(f"Unexpected error processing match {match_id}")


def process_match(lol_watcher, match_id, result):
    my_region = "europe"
    retries = 5
    success = False

    for i in range(retries):
        try:
            match = lol_watcher.match.by_id(my_region, match_id)
            success = True
            break
        except ApiError as err:
            if err.response.status_code == 429:
                wait_for_rate_limit(err)
                continue
            elif err.response.status_code == 404:
                logger.error("Summoner with that ridiculous name not found.")
                result.drop.append(match_id)
                break
            elif err.response.status_code == 403:
                logger.error("Forbidden.")
                result.forbidden.append(match_id)
                break
            else:
                logger.debug(err)
                break
        except:
            logger.error(f"Unexpected error processing match {match_id}")
            break

    if not success:
        logger.debug(f"Failed to fetch match {match_id}")
        return

    if match["info"]["gameEndTimestamp"] < (time.time() - MAX_MATCH_AGE) * 1000:
        result.skip.append(match_id)
        logger.info(f"Old Match: {match['info']['gameEndTimestamp']}/{match_id}")
        return

    if match["info"]["gameType"] not in ["MATCHED_GAME"]:
        result.skip.append(match_id)
        logger.info(f"Unwanted Type Match: {match['info']['gameType']}/{match_id}")
        return
    elif match["info"]["gameMode"] not in ["CLASSIC", "ARAM"]:
        result.skip.append(match_id)
        logger.info(f"Unwanted Mode Match: {match['info']['gameMode']}/{match_id}")
        return

    patch = ".".join(match["info"]["gameVersion"].split(".")[:2])
    current_patch = get_patch()

    if patch != current_patch:
        if patch_number(patch) < patch_number(current_patch):
            result.skip.append(match_id)
        else:
            # Data Dragon does not know this patch yet
            result.drop.append(match_id)
        return

    success = False
    for i in range(retries):
        try:
            timeline_info = timeline.parse_timeline(lol_watcher, my_region, match_id)
            success = True
            break
        except ApiError as err:
            if err.response.status_code == 429:
                wait_for_rate_limit(err)
                continue
            elif err.response.status_code == 404:
                logger.error("Summoner with that ridiculous name not found.")
                result.drop.append(match_id)
                break
            elif err.response.status_code == 403:
                logger.error("Forbidden.")
                result.forbidden.append(match_id)
                break
            else:
                logger.debug(err)
                break
        except:
            logger.error(f"Unexpected error processing Timeline for match {match_id}")
            break

    if not success:
        logger.debug(f"Failed to fetch timeline for match {match_id}")
        return

    builds = []
    events = {}

    for participant in match["info"]["participants"]:
        participant_events = timeline_info[participant["participantId"]]
        events[participant["championId"]] = participant_events
        stat_perks = participant["perks"]["statPerks"]
        primary, sub = participant["perks"]["styles"][:2]

        builds.append(
            {
                "matchId": match_id,
                "gameEndTimestamp": match["info"]["gameEndTimestamp"],
                "championId": participant["championId"],
                "championName": participant["championName"],
                "teamPosition": participant["teamPosition"],
                "individualPosition": participant["individualPosition"],
                "lane": participant["lane"],
                "item0": participant["item0"],
                "item1": participant["item1"],
                "item2": participant["item2"],
                "item3": participant["item3"],
                "item4": participant["item4"],
                "item5": participant["item5"],
                "item6": participant["item6"],
                # Only the ids, the full events are in TIMELINES
                "start_items": json.dumps([e["itemId"] for e in participant_events["START_ITEMS"]]),
                "items": json.dumps([e["itemId"] for e in participant_events["ITEMS"]]),
                "skills": json.dumps([e["skillSlot"] for e in participant_events["SKILL_LEVEL_UP"]]),
                "summoner1Id": participant["summoner1Id"],
                "summoner2Id": participant["summoner2Id"],
                "win": participant["win"],
                "defense": stat_perks["defense"],
                "flex": stat_perks["flex"],
                "offense": stat_perks["offense"],
                "primaryStyle": primary["style"],
                "primaryPerk1": primary["selections"][0]["perk"],
                "primaryPerk2": primary["selections"][1]["perk"],
                "primaryPerk3": primary["selections"][2]["perk"],
                "primaryPerk4": primary["selections"][3]["perk"],
                "subStyle": sub["style"],
                "subPerk1": sub["selections"][0]["perk"],
                "subPerk2": sub["selections"][1]["perk"],
                "patch": patch,
            }
        )

    # Only complete matches are stored
    (result.builds if match["info"]["gameMode"] == "CLASSIC" else result.aram).extend(builds)
    result.timelines.append(
        {
            "matchId": match_id,
            "gameEndTimestamp": match["info"]["gameEndTimestamp"],
            "data": timeline.pack_timeline(events),
        }
    )

    logger.info(f"Match: {match_id}")
    result.stored.append(match_id)
