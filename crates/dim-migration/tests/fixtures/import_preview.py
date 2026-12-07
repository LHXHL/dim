import json
from pathlib import Path

inject = ["sessionImport"]
provides = {}


async def apply(ctx, config):
    plan = await ctx.use("sessionImport").preview(config["transcript"])
    Path(config["output"]).write_text(json.dumps(plan), encoding="utf-8")
