import numpy, json, ast
from models.statics_db import ITEMS, CHAMPIONS
from models.dynamics_db import BUILDS, ARAM
from models.builds_db import FINALBUILDS
import time
from peewee import fn
from joblib import Parallel, delayed, effective_n_jobs, parallel_backend
import logging, os
from statics import get_patch, previous_patch


class MyFilter(object):
    def __init__(self, level):
        self.__level = level

    def filter(self, logRecord):
        return logRecord.levelno <= self.__level


if not os.path.exists("../../../log"):
    os.mkdir("../../../log")

# Create a custom logger
logger = logging.getLogger(__name__)
logger.setLevel(logging.DEBUG)

# Create handlers
c_handler = logging.StreamHandler()
f_handler = logging.FileHandler("../../../log/sorting.log")
debug_handler = logging.FileHandler("../../../log/debug.log")
c_handler.setLevel(logging.INFO)
f_handler.setLevel(logging.INFO)
debug_handler.setLevel(logging.DEBUG)

# Create formatters and add it to handlers
c_format = logging.Formatter("%(asctime)s - %(name)s - %(levelname)s - T:%(thread)d/%(threadName)s - %(message)s")
f_format = logging.Formatter("%(asctime)s - %(name)s - %(levelname)s - T:%(thread)d/%(threadName)s - %(message)s")
debug_format = logging.Formatter("%(asctime)s - %(name)s - %(levelname)s - T:%(thread)d/%(threadName)s - %(message)s")
c_handler.setFormatter(c_format)
f_handler.setFormatter(f_format)
debug_handler.setFormatter(debug_format)

# Set Filters
debug_handler.addFilter(MyFilter(logging.DEBUG))

# Add handlers to the logger
logger.addHandler(c_handler)
logger.addHandler(f_handler)
logger.addHandler(debug_handler)


def init():
    logger.info("Initialize Items")
    items_all = ITEMS.select()

    valid_items, valid_start_items, valid_boots, valid_support_items = [], [], [], []

    for item in items_all:
        if "Trinket" not in item.tags:
            valid_start_items.append(int(item.id))
            if (
                (int(item.depth) in [2, 3, 4] or item.into == "0")
                and "1001" not in item.from_
                and "Boots" not in item.tags
                and "Consumable" not in item.tags
                and "GoldPer" not in item.tags
                and "Jungle" not in item.tags
                and "Lane" not in item.tags
                and int(ast.literal_eval(item.gold)['base']) != 0
                and ast.literal_eval(item.gold)['purchasable']
                and (ast.literal_eval(item.maps)['11'] or ast.literal_eval(item.maps)['12'])
                and (ast.literal_eval(item.into) == 0 or len(ast.literal_eval(item.into)) == 1)
            ):
                valid_items.append(int(item.id))

            # Track completed support upgrades separately so they can be surfaced for utility role core items.
            if (
                (int(item.depth) in [2, 3, 4] or item.into == "0")
                and "GoldPer" in item.tags
                and "Boots" not in item.tags
                and "Consumable" not in item.tags
                and "Jungle" not in item.tags
                and ("Lane" not in item.tags or (isinstance(ast.literal_eval(item.from_), list) and len(ast.literal_eval(item.from_)) > 0))
                and ast.literal_eval(item.gold)['purchasable']
                and (ast.literal_eval(item.maps)['11'] or ast.literal_eval(item.maps)['12'])
                and (ast.literal_eval(item.into) == 0 or len(ast.literal_eval(item.into)) == 1)
            ):
                valid_support_items.append(int(item.id))

            if "1001" in item.from_:
                valid_boots.append(int(item.id))

    for item in valid_items[:]:
        if(ITEMS.get(ITEMS.id == item).from_ != "0"):
            for rem in ast.literal_eval(ITEMS.get(ITEMS.id == item).from_):
                if int(rem) in valid_items:
                    valid_items.remove(int(rem))

    for item in valid_support_items[:]:
        if(ITEMS.get(ITEMS.id == item).from_ != "0"):
            for rem in ast.literal_eval(ITEMS.get(ITEMS.id == item).from_):
                if int(rem) in valid_support_items:
                    valid_support_items.remove(int(rem))

    logger.info("Initialize Items finished")

    return valid_items, valid_start_items, valid_boots, valid_support_items


# With fewer games on the current patch, a build also uses the games of the previous patch
MIN_GAMES = int(os.getenv("LEAGUEBUILDS_MIN_GAMES", "100"))


def load_builds(table, champion):
    """All stored games of a champion, from every position and patch"""
    return list(
        table.select(
            table.teamPosition,
            table.item0,
            table.item1,
            table.item2,
            table.item3,
            table.item4,
            table.item5,
            table.start_items,
            table.items,
            table.skills,
            table.summoner1Id,
            table.summoner2Id,
            table.win,
            table.defense,
            table.flex,
            table.offense,
            table.primaryStyle,
            table.primaryPerk1,
            table.primaryPerk2,
            table.primaryPerk3,
            table.primaryPerk4,
            table.subStyle,
            table.subPerk1,
            table.subPerk2,
            table.patch,
        )
        .where(table.championId == str(champion))
        .dicts()
    )


def count_entries(table):
    """Number of stored players by patch"""
    query = table.select(table.patch, fn.COUNT(table.patch)).group_by(table.patch)
    return dict(query.tuples())


def choose_games(builds, entries, patch):
    """Games of the current patch, with the previous patch added if there are too few.

    Returns the games and the number of all stored players on the same patches.
    """
    patches = [patch]
    games = [build for build in builds if build["patch"] == patch]
    if len(games) < MIN_GAMES:
        patches.append(previous_patch(entries, patch))
        games = [build for build in builds if build["patch"] in patches]
    return games, sum(entries.get(p, 0) for p in patches)


def parse_ids(text, key):
    """Ids from a JSON list. Rows from older server versions hold the full events instead."""
    if text.startswith("[{"):
        return [event[key] for event in ast.literal_eval(text)]
    return json.loads(text)


def parse_events(build):
    """Parse a game only once, it is used for its position and for all positions together"""
    if "start_item_ids" not in build:
        build["start_item_ids"] = parse_ids(build["start_items"], "itemId")
        build["item_ids"] = parse_ids(build["items"], "itemId")
        build["skill_slots"] = parse_ids(build["skills"], "skillSlot")


def info(builds, n_entries, champion, position, valid_items, valid_start_items, valid_boots, valid_support_items):
    champ_n_picked = len(builds)
    champ_pickrate = champ_n_picked / n_entries * 10

    runes = []
    summs = []
    items = []
    support_items = []
    start_items = []
    items_build = []
    skills = []
    boots = []
    wins = []

    for build in builds:
        parse_events(build)
        runes.append(
            json.dumps(
                {
                    "primaryStyle": build["primaryStyle"],
                    "primaryPerk1": build["primaryPerk1"],
                    "primaryPerk2": build["primaryPerk2"],
                    "primaryPerk3": build["primaryPerk3"],
                    "primaryPerk4": build["primaryPerk4"],
                    "subStyle": build["subStyle"],
                    "subPerk1": build["subPerk1"],
                    "subPerk2": build["subPerk2"],
                    "defense": build["defense"],
                    "flex": build["flex"],
                    "offense": build["offense"],
                }
            )
        )

        summs.append(build["summoner1Id"])
        summs.append(build["summoner2Id"])
        
        wins.append(build["win"])

        for item in [
            build["item0"],
            build["item1"],
            build["item2"],
            build["item3"],
            build["item4"],
            build["item5"],
        ]:
            if int(item) in valid_items:
                items.append(int(item))
            if str(position).lower() == "utility" and int(item) in valid_support_items:
                support_items.append(int(item))

        start_item_list = []
        for item in build["start_item_ids"]:
            if item in valid_start_items:
                start_item_list.append(item)
        if start_item_list:
            start_items.append(json.dumps(start_item_list))

        items_build_list = []
        boots_list = []
        for item in build["item_ids"]:
            if item in valid_items:
                items_build_list.append(item)
            elif item in valid_boots:
                boots_list.append(item)
        if items_build_list and len(items_build_list) > 2:
            items_build.append(json.dumps(items_build_list[0:3]))
        if boots_list and len(boots_list) > 0:
            boots.append(json.dumps(boots_list[0]))

        skills_list = build["skill_slots"]
        if skills_list and len(skills_list) > 7:
            skills.append(json.dumps(skills_list[0:8]))

    # Assuming wins is a list of bools
    # Calculate winrate over all builds
    champ_winrate = numpy.sum(wins) / len(wins)

    # Sort everything by popularity and return most popular runes, summs, etc.
    rune = sort_runes(runes)

    summ = sort_summs(summs)

    item = sort_items(items)

    if str(position).lower() == "utility" and len(support_items) > 0:
        top_support_item = sort_items(support_items)[0]
        if top_support_item in item:
            item.remove(top_support_item)
        item.insert(0, top_support_item)
        logger.debug(
            "Utility support core override: champion=%s position=%s support_item=%s core_items=%s",
            champion,
            position,
            top_support_item,
            item[:6],
        )

    start_item = sort_start_items(start_items)

    item_build = sort_items_build(items_build)

    skill_order = sort_skills(skills)

    boot = sort_boots(boots)

    return (rune, summ, item, start_item, item_build, skill_order, boot, champ_winrate, champ_pickrate)


def sort_runes(runes):
    rune, rune_count = numpy.unique(runes, return_counts=True)
    rune_count_sort_ind = numpy.argsort(-rune_count)

    # if (len(rune)==0):
    #    return []

    if len(rune[rune_count_sort_ind]) < 3:
        return [json.loads(rune[rune_count_sort_ind][0])]
    else:
        return [
            json.loads(rune[rune_count_sort_ind][0]),
            json.loads(rune[rune_count_sort_ind][1]),
            json.loads(rune[rune_count_sort_ind][2]),
        ]


def sort_summs(summs):
    summ, summ_count = numpy.unique(summs, return_counts=True)
    summ_count_sort_ind = numpy.argsort(-summ_count)

    # if (len(summ)==0):
    #    return []

    return summ[summ_count_sort_ind][0:2].tolist()


def sort_items(items):
    item, item_count = numpy.unique(items, return_counts=True)
    item_count_sort_ind = numpy.argsort(-item_count)
    sorted_items = []

    # if (len(item)==0):
    #    return []

    for i in item[item_count_sort_ind].tolist():
        sorted_items.append(int(i))

    return sorted_items


def sort_start_items(start_items):
    start_item, start_item_count = numpy.unique(start_items, return_counts=True)
    start_item_count_sort_ind = numpy.argsort(-start_item_count)

    # if (len(start_item)==0):
    #    return []

    if len(start_item[start_item_count_sort_ind]) < 3:
        return [json.loads(start_item[start_item_count_sort_ind][0])]
    else:
        return [
            json.loads(start_item[start_item_count_sort_ind][0]),
            json.loads(start_item[start_item_count_sort_ind][1]),
            json.loads(start_item[start_item_count_sort_ind][2]),
        ]


def sort_items_build(items_build):
    item_build, item_build_count = numpy.unique(items_build, return_counts=True)
    item_build_count_sort_ind = numpy.argsort(-item_build_count)

    # if (len(item_build)==0):
    #    return []

    if len(item_build[item_build_count_sort_ind]) < 3:
        return [json.loads(item_build[item_build_count_sort_ind][0])]
    else:
        return [
            json.loads(item_build[item_build_count_sort_ind][0]),
            json.loads(item_build[item_build_count_sort_ind][1]),
            json.loads(item_build[item_build_count_sort_ind][2]),
        ]


def sort_skills(skills):
    skill, skill_count = numpy.unique(skills, return_counts=True)
    skill_count_sort_ind = numpy.argsort(-skill_count)

    # if (len(skill)==0):
    #    return []

    return json.loads(skill[skill_count_sort_ind][0])


def sort_boots(boots):
    boot, boot_count = numpy.unique(boots, return_counts=True)
    boot_count_sort_ind = numpy.argsort(-boot_count)

    # Cassiopeia fix
    if len(boot) == 0:
        return []

    if len(boot[boot_count_sort_ind]) < 3:
        return [json.loads(boot[boot_count_sort_ind][0])]
    else:
        return [
            json.loads(boot[boot_count_sort_ind][0]),
            json.loads(boot[boot_count_sort_ind][1]),
            json.loads(boot[boot_count_sort_ind][2]),
        ]


def sort_pro():
    logger.info("Sorting started")
    start = time.time()
    champion_query = CHAMPIONS.select()

    valid = [set(ids) for ids in init()]
    patch = get_patch()
    entries = {table: count_entries(table) for table in (BUILDS, ARAM)}
    njobs = effective_n_jobs()
    logger.info(f"effective_n_jobs: {njobs}")
    with parallel_backend("loky"):
        try:
            Parallel(n_jobs=njobs)(
                delayed(pro_worker)(
                    champion, entries[BUILDS], entries[ARAM], patch, *valid
                )
                for champion in champion_query
            )
        except Exception as e:
            logger.info(f"ERROR!:{e}")

    from joblib.externals.loky import get_reusable_executor

    get_reusable_executor().shutdown(wait=True)

    logger.info(f"Sorting finished in: {time.time() - start}")


def pro_worker(champion, builds_entries, aram_entries, patch, *valid):
    logger.info(f"Sorting started for:\t{champion}\t{os.getpid()}")

    builds = [build for build in load_builds(BUILDS, champion.key) if build["teamPosition"] != ""]
    aram = load_builds(ARAM, champion.key)

    for position in ["", "top", "bottom", "jungle", "utility", "middle", "aram"]:
        start = time.time()

        if position == "aram":
            games, n_entries = choose_games(aram, aram_entries, patch)
        else:
            games, n_entries = choose_games(
                [build for build in builds if position in ("", build["teamPosition"].lower())],
                builds_entries,
                patch,
            )

        if not games:
            logger.debug(f"Champion: {champion}\tPosition: {position}\tno games")
            continue

        try:
            rune, summ, item, start_item, item_build, skills, boots, champ_winrate, champ_pickrate = info(
                games, n_entries, champion.key, position, *valid
            )
        except Exception as e:
            logger.info(
                f"Champion: {champion}\tPosition: {position}\t{time.time() - start}\tFAILED!"
            )
            logger.warning(e)
            continue

        FINALBUILDS.replace(
            championId=champion.key,
            runes=rune,
            summ=summ,
            item=item,
            start_item=start_item,
            item_build=item_build,
            skill_order=skills,
            position=position,
            boots=boots,
            champ_winrate=champ_winrate,
            champ_pickrate=champ_pickrate,
        ).execute()

        logger.debug(
            f"****************{champion.name}\n{rune}\n{summ}\n{item}\n{start_item}\n{item_build}\n{skills}\n{boots}\n{champ_winrate}\n{champ_pickrate}\n****************"
        )

        logger.info(
            f"Champion: {champion}\tPosition: {position}\t{time.time() - start}"
        )
