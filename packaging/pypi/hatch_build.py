"""Hatchling build hook mapping the staged platform binary into .data/scripts/."""

import os

from hatchling.builders.hooks.plugin.interface import BuildHookInterface


class CustomBuildHook(BuildHookInterface):
    def initialize(self, version, build_data):
        exe = os.environ.get("OOMTOP_WHEEL_BIN", "oomtop")
        build_data["shared_scripts"][f"build/bin/{exe}"] = exe
