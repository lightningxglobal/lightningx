#!/bin/sh
# per-thread CPU snapshot of the bench processes (diagnostic)
top -b -H -n 1 -w 200 | head -60 > "$1/threadtop.txt"
