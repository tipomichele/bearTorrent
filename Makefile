.PHONY: build run
build:
	@bash scripts/build.sh

run: build
	open ".build/Bear Torrent.app"
