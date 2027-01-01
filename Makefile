.PHONY: build run
build:
	@bash scripts/build.sh

run: build
	open ".build/Bear Torrent.app"

.PHONY: native dmg test-engine
native:
	@bash scripts/build-native.sh

dmg: native
	@bash scripts/build-dmg.sh

test-engine:
	@bash scripts/engine-cargo.sh test --locked --offline

.PHONY: test-native
test-native: native
	xcrun swiftc -swift-version 5 -parse-as-library -module-cache-path .build/modules \
		-D BEAR_NATIVE Sources/BearTorrent/NativeSession.swift tests/native_session.swift -o .build/check-session
	.build/check-session
	xcrun swiftc -swift-version 5 -parse-as-library -module-cache-path .build/modules \
		-D BEAR_NATIVE -I engine/include Sources/BearTorrent/Engine.swift Sources/BearTorrent/NativeEngine.swift Sources/BearTorrent/NativeSession.swift \
		tests/native_engine.swift engine/target/release/libbear_engine.a -o .build/check-native
	python3 -B tests/native_engine.py
