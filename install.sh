#! /bin/env bash

BIN=./target/release/fm
INSTALL_DIR=~/.local/bin/;

cargo build --release;
mv -v ${BIN} ${INSTALL_DIR};
