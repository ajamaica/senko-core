#!/usr/bin/env python3
"""Run the real Objective-C FFmpeg handler and Rust adapters on an iOS simulator.
Usage: check_swift_ffmpeg.py <simulator libsenko_core.a> <output dir> <simulator UUID>
Requires simulator FFmpeg frameworks built with deps/build_ffmpeg.sh.
"""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from prepare_alpine import prepare


def main():
    library, output = (Path(value).resolve() for value in sys.argv[1:3])
    simulator = sys.argv[3]
    repo = Path(__file__).resolve().parents[5]
    output.mkdir(parents=True, exist_ok=True)
    sdk = subprocess.check_output(['xcrun', '--sdk', 'iphonesimulator', '--show-sdk-path'], text=True).strip()
    version = subprocess.check_output(['xcrun', '--sdk', 'iphonesimulator', '--show-sdk-version'], text=True).strip()
    target = f'arm64-apple-ios{version}-simulator'
    frameworks = repo/'deps/frameworks'
    # The production Swift ObjC selectors; implementations below are the real
    # Foundation runtime adapters, not a fake filesystem or fake FFmpeg.
    (output/'Senko-Swift.h').write_text('''#import <Foundation/Foundation.h>
@interface RustNativeInvocation : NSObject
@property(class, readonly) RustNativeInvocation *current;
@property(readonly) BOOL isCancelled;
- (NSString *)hostPath:(NSString *)path writing:(BOOL)writing;
@end
@interface RustNativeRegistry : NSObject
+ (int32_t)registerName:(NSString *)name handler:(int32_t (^)(int32_t, char **, int32_t, int32_t, int32_t))handler;
+ (int32_t)setAbortName:(NSString *)name handler:(BOOL (^)(int32_t))handler;
@end
''')
    objects = []
    for source in [repo/'src/ios/NativeOffloads/FFmpegOffload.m', Path(__file__).with_name('ffmpeg_bridge.m')]:
        obj = output/(source.stem+'.o')
        subprocess.run(['xcrun', 'clang', '-target', target, '-isysroot', sdk, '-fobjc-arc', '-fblocks', '-Wno-nullability-completeness',
                        '-F', str(frameworks), '-I', str(output), '-I', str(repo/'src/ios/NativeOffloads'),
                        '-c', str(source), '-o', str(obj)], check=True)
        objects.append(str(obj))
    names = ['RustRuntimeSession', 'RustRuntimeProcess', 'RuntimeCPUGovernor', 'RuntimeMountObserver',
             'RustRuntimeKernel', 'RustRuntimeFiles', 'RustRuntimeNativeIO', 'RustNativeInvocation',
             'RustNativeRegistry', 'RustRuntimeLegacyImport']
    binary = output/'swift-ffmpeg-test'
    subprocess.run(['xcrun', 'swiftc', '-target', target, '-sdk', sdk, '-I', str(repo/'src/shared/core/include'),
                    '-F', str(frameworks), '-framework', 'FFmpeg', '-Xlinker', '-rpath', '-Xlinker', str(frameworks),
                    '-Xlinker', '-dead_strip', *(str(repo/'src/ios/Terminal'/f'{name}.swift') for name in names),
                    str(Path(__file__).with_name('swift_ffmpeg.swift')), *objects, str(library), '-o', str(binary)], check=True)
    with tempfile.TemporaryDirectory(prefix='senko-media-') as directory:
        root = Path(directory)
        source = prepare(root, os.environ.get('SENKO_RUNTIME_ALPINE_ARCHIVE'))
        subprocess.run(['xcrun', 'simctl', 'spawn', simulator, str(binary), str(source), str(root/'state')], check=True, timeout=120)


if __name__ == '__main__':
    main()
