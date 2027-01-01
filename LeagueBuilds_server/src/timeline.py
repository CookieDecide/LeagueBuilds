import json, zlib
from models.dynamics_db import TIMELINES

# Purchases in the first minute (in ms) are starting items. Nobody is back in the shop that early.
START_ITEMS_UNTIL = 60000


def pack_timeline(events):
    """events: {championId: {"START_ITEMS": [...], "ITEMS": [...], "SKILL_LEVEL_UP": [...]}}"""
    return zlib.compress(json.dumps(events, separators=(",", ":")).encode())


def load_timeline(match_id):
    """All stored events of a match by championId (as text), or None if there are none."""
    row = TIMELINES.get_or_none(TIMELINES.matchId == match_id)
    return json.loads(zlib.decompress(row.data)) if row else None


def parse_timeline(lol_watcher, my_region, matchId):
    participants = {
        1: {
            "SKILL_LEVEL_UP": [],
            "START_ITEMS": [],
            "ITEMS": [],
        },
        2: {
            "SKILL_LEVEL_UP": [],
            "START_ITEMS": [],
            "ITEMS": [],
        },
        3: {
            "SKILL_LEVEL_UP": [],
            "START_ITEMS": [],
            "ITEMS": [],
        },
        4: {
            "SKILL_LEVEL_UP": [],
            "START_ITEMS": [],
            "ITEMS": [],
        },
        5: {
            "SKILL_LEVEL_UP": [],
            "START_ITEMS": [],
            "ITEMS": [],
        },
        6: {
            "SKILL_LEVEL_UP": [],
            "START_ITEMS": [],
            "ITEMS": [],
        },
        7: {
            "SKILL_LEVEL_UP": [],
            "START_ITEMS": [],
            "ITEMS": [],
        },
        8: {
            "SKILL_LEVEL_UP": [],
            "START_ITEMS": [],
            "ITEMS": [],
        },
        9: {
            "SKILL_LEVEL_UP": [],
            "START_ITEMS": [],
            "ITEMS": [],
        },
        10: {
            "SKILL_LEVEL_UP": [],
            "START_ITEMS": [],
            "ITEMS": [],
        },
    }

    timeline = lol_watcher.match.timeline_by_match(my_region, matchId)

    for frame in timeline["info"]["frames"]:
        for event in frame["events"]:
            # Only interested in Events with ParticipantID
            if "participantId" not in event:
                continue
            # skipping 0 because this is not an actual player, but game events
            if event["participantId"] not in range(1, 11):
                continue

            if event["type"] == "SKILL_LEVEL_UP":
                participants[event["participantId"]]["SKILL_LEVEL_UP"].append(event)
                continue
            elif event["type"] == "ITEM_PURCHASED":
                if int(event["timestamp"]) < START_ITEMS_UNTIL:
                    participants[event["participantId"]]["START_ITEMS"].append(event)
                else:
                    participants[event["participantId"]]["ITEMS"].append(event)
                continue
            elif event["type"] == "ITEM_SOLD":
                # Sold again right away, so the player started with something else
                start_items = participants[event["participantId"]]["START_ITEMS"]
                if int(event["timestamp"]) < START_ITEMS_UNTIL:
                    for index in reversed(range(len(start_items))):
                        if start_items[index]["itemId"] == event["itemId"]:
                            del start_items[index]
                            break
                continue
            elif event["type"] == "ITEM_UNDO":
                if int(event["afterId"]) == 0:
                    if int(event["timestamp"]) < START_ITEMS_UNTIL:
                        participants[event["participantId"]]["START_ITEMS"].pop()
                    else:
                        try:
                            participants[event["participantId"]]["ITEMS"].pop()
                        except:
                            participants[event["participantId"]]["START_ITEMS"].pop()
                else:
                    if int(event["timestamp"]) < START_ITEMS_UNTIL:
                        participants[event["participantId"]]["START_ITEMS"].append(
                            {
                                "itemId": event["afterId"],
                                "participantId": event["participantId"],
                                "timestamp": event["timestamp"],
                                "type": "ITEM_PURCHASED",
                            }
                        )
                    else:
                        participants[event["participantId"]]["ITEMS"].append(
                            {
                                "itemId": event["afterId"],
                                "participantId": event["participantId"],
                                "timestamp": event["timestamp"],
                                "type": "ITEM_PURCHASED",
                            }
                        )
                continue

    return participants
