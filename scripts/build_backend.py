"""Build the integrated Flutter bundle after scripts/prepare_backend.py and FRB generation."""
from baseline_build import main
from prepare_backend import DESKTOP
from stage_sidecar import stage

if __name__ == "__main__":
    main(DESKTOP, stage)
