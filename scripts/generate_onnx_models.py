#!/usr/bin/env python3
"""Generates the deterministic M3 ONNX decision models.

The models are tiny, fully connected graphs with fixed weights over the
shared feature vector defined by the Rust feature pipeline. They are not
trained: they encode the direction/volatility prior used by the default
regime classifier and setup scorer, and exist so the inference path, model
versioning, and provenance are exercised end to end.

Requires: pip install onnx numpy
Run from the repo root: python3 scripts/generate_onnx_models.py
"""

from __future__ import annotations

import hashlib
import json
from pathlib import Path

import numpy as np
import onnx
from onnx import TensorProto, helper

ROOT = Path(__file__).resolve().parent.parent
MODELS = ROOT / "models"

FEATURES = [
    "ret_5",
    "ret_20",
    "ema_spread",
    "volatility",
    "spread",
    "volume_ratio",
    "tick_momentum",
    "range_position",
]
REGIMES = ["trending_up", "trending_down", "ranging"]
VERSION = "1.0.0"

# Rows: regime logits over the 8 normalized features.
REGIME_W = np.array(
    [
        [10.0, 8.0, 8.0, -2.0, -1.0, 0.5, 2.0, 2.0],   # trending_up
        [-10.0, -8.0, -8.0, -2.0, -1.0, 0.5, -2.0, -2.0],  # trending_down
        [0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0],          # ranging
    ],
    dtype=np.float32,
)
REGIME_B = np.array([0.0, 0.0, 0.5], dtype=np.float32)

# Setup score logit: positive momentum/trend, penalized by spread/volatility.
SETUP_W = np.array(
    [[5.0, 4.0, 4.0, -1.0, -2.0, 0.5, 1.0, 0.0]], dtype=np.float32
)
SETUP_B = np.array([-0.5], dtype=np.float32)


def linear_softmax_graph(weights: np.ndarray, bias: np.ndarray, output: str) -> onnx.ModelProto:
    weights = weights.T
    weight = helper.make_tensor(
        "weights", TensorProto.FLOAT, list(weights.shape), weights.flatten().tolist()
    )
    bias_t = helper.make_tensor(
        "bias", TensorProto.FLOAT, list(bias.shape), bias.flatten().tolist()
    )
    nodes = [
        helper.make_node("MatMul", ["features", "weights"], ["logits"]),
        helper.make_node("Add", ["logits", "bias"], ["biased"]),
        helper.make_node("Softmax", ["biased"], [output], axis=1),
    ]
    graph = helper.make_graph(
        nodes,
        f"{output}_graph",
        [helper.make_tensor_value_info("features", TensorProto.FLOAT, [1, len(FEATURES)])],
        [helper.make_tensor_value_info(output, TensorProto.FLOAT, [1, weights.shape[1]])],
        initializer=[weight, bias_t],
    )
    model = helper.make_model(
        graph,
        producer_name="aegis-mt",
        opset_imports=[helper.make_opsetid("", 17)],
    )
    model.ir_version = 9
    onnx.checker.check_model(model)
    return model


def linear_sigmoid_graph(weights: np.ndarray, bias: np.ndarray, output: str) -> onnx.ModelProto:
    weights = weights.T
    weight = helper.make_tensor(
        "weights", TensorProto.FLOAT, list(weights.shape), weights.flatten().tolist()
    )
    bias_t = helper.make_tensor(
        "bias", TensorProto.FLOAT, list(bias.shape), bias.flatten().tolist()
    )
    nodes = [
        helper.make_node("MatMul", ["features", "weights"], ["logits"]),
        helper.make_node("Add", ["logits", "bias"], ["biased"]),
        helper.make_node("Sigmoid", ["biased"], [output]),
    ]
    graph = helper.make_graph(
        nodes,
        f"{output}_graph",
        [helper.make_tensor_value_info("features", TensorProto.FLOAT, [1, len(FEATURES)])],
        [helper.make_tensor_value_info(output, TensorProto.FLOAT, [1, weights.shape[1]])],
        initializer=[weight, bias_t],
    )
    model = helper.make_model(
        graph,
        producer_name="aegis-mt",
        opset_imports=[helper.make_opsetid("", 17)],
    )
    model.ir_version = 9
    onnx.checker.check_model(model)
    return model


def write_model(name: str, model: onnx.ModelProto) -> dict:
    path = MODELS / name
    data = model.SerializeToString()
    path.write_bytes(data)
    return {
        "file": name,
        "sha256": hashlib.sha256(data).hexdigest(),
        "bytes": len(data),
    }


def main() -> None:
    MODELS.mkdir(parents=True, exist_ok=True)
    regime = linear_softmax_graph(REGIME_W, REGIME_B, "regime_probs")
    setup = linear_sigmoid_graph(SETUP_W, SETUP_B, "setup_score")

    manifest = {
        "version": VERSION,
        "features": FEATURES,
        "regimes": REGIMES,
        "models": {
            "regime": write_model("regime_v1.onnx", regime),
            "setup": write_model("setup_v1.onnx", setup),
        },
    }
    (MODELS / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    main()
