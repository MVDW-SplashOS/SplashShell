project('splash-overview', 'cpp',
  version: '0.1.0',
  license: 'GPL-2.0-or-later',
  default_options: ['cpp_std=c++17', 'buildtype=release', 'warning_level=2'])

wayfire = dependency('wayfire')
wlroots = dependency('wlroots-0.20')
cairo   = dependency('cairo')

plugindir   = wayfire.get_variable(pkgconfig: 'plugindir')
metadatadir = wayfire.get_variable(pkgconfig: 'metadatadir')

# helpers Wayfire installs as static libraries for out-of-tree plugins
cpp = meson.get_compiler('cpp')
libdir = wayfire.get_variable(pkgconfig: 'libdir')
move_drag = cpp.find_library('wayfire-move-drag-interface', dirs: libdir)

shared_module('splash-overview', 'splash-overview.cpp',
  dependencies: [wayfire, wlroots, cairo, move_drag],
  cpp_args: ['-DWLR_USE_UNSTABLE', '-DWAYFIRE_PLUGIN'],
  install: true,
  install_dir: plugindir)

shared_module('splash-displays', 'splash-displays.cpp',
  dependencies: [wayfire, wlroots],
  cpp_args: ['-DWLR_USE_UNSTABLE', '-DWAYFIRE_PLUGIN'],
  install: true,
  install_dir: plugindir)

shared_module('splash-capture', 'splash-capture.cpp',
  dependencies: [wayfire, wlroots, dependency('libdrm').partial_dependency(includes: true, compile_args: true)],
  cpp_args: ['-DWLR_USE_UNSTABLE', '-DWAYFIRE_PLUGIN'],
  install: true,
  install_dir: plugindir)

shared_module('splash-windows', 'splash-windows.cpp',
  dependencies: [wayfire, wlroots],
  cpp_args: ['-DWLR_USE_UNSTABLE', '-DWAYFIRE_PLUGIN'],
  install: true,
  install_dir: plugindir)

shared_module('splash-tiling', 'splash-tiling.cpp',
  dependencies: [wayfire, wlroots, move_drag],
  cpp_args: ['-DWLR_USE_UNSTABLE', '-DWAYFIRE_PLUGIN'],
  install: true,
  install_dir: plugindir)

shared_module('splash-decoration', 'splash-decoration.cpp',
  dependencies: [wayfire, wlroots, cairo, dependency('pangocairo'),
    dependency('libdrm').partial_dependency(includes: true, compile_args: true)],
  cpp_args: ['-DWLR_USE_UNSTABLE', '-DWAYFIRE_PLUGIN'],
  install: true,
  install_dir: plugindir)

test('display-geometry', executable('test-display-geometry', 'test-display-geometry.cpp'))
test('tiling-layout', executable('test-tiling-layout', 'test-tiling-layout.cpp'))

install_data('splash-overview.xml', 'splash-displays.xml', 'splash-capture.xml', 'splash-windows.xml', 'splash-tiling.xml', 'splash-decoration.xml', install_dir: metadatadir)
