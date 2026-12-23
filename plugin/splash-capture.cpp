/*
 * splash-capture: a picture of one window, for splash-shell's screenshots.
 * What screen capture protocols give is a whole monitor, with whatever lies
 * over the window; this is the window by itself, see-through corners included.
 *
 * IPC: splash-capture/window {id, path} writes the pixels (BGRA,
 * premultiplied, no padding) to the new file `path` and answers with their
 * width and height.
 */
#include <wayfire/core.hpp>
#include <wayfire/plugin.hpp>
#include <wayfire/render.hpp>
#include <wayfire/scene-operations.hpp>
#include <wayfire/toplevel-view.hpp>
#include <wayfire/plugins/common/shared-core-data.hpp>
#include <wayfire/plugins/ipc/ipc-helpers.hpp>
#include <wayfire/plugins/ipc/ipc-method-repository.hpp>

#include <algorithm>
#include <cmath>
#include <vector>
#include <fcntl.h>
#include <unistd.h>
#include <drm_fourcc.h>

namespace splash
{
static bool write_new(const std::string& path, const std::vector<uint8_t>& data)
{
    int fd = open(path.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
    if (fd < 0)
    {
        return false;
    }

    size_t done = 0;
    while (done < data.size())
    {
        ssize_t n = write(fd, data.data() + done, data.size() - done);
        if ((n < 0) && (errno == EINTR))
        {
            continue;
        }

        if (n <= 0)
        {
            break;
        }

        done += n;
    }

    close(fd);
    if (done < data.size())
    {
        unlink(path.c_str());
    }

    return done == data.size();
}

class splash_capture_t : public wf::plugin_interface_t
{
    wf::shared_data::ref_ptr_t<wf::ipc::method_repository_t> ipc_repo;

    wf::ipc::method_callback ipc_window = [=] (const wf::json_t& data) -> wf::json_t
    {
        auto id   = wf::ipc::json_get_uint64(data, "id");
        auto path = wf::ipc::json_get_string(data, "path");
        auto view = wf::toplevel_cast(wf::ipc::find_view_by_id(id));
        if (!view || !view->is_mapped() || !view->get_output())
        {
            return wf::ipc::json_error("no such window");
        }

        wf::auxilliary_buffer_t buffer;
        view->take_snapshot(buffer);
        const auto size = buffer.get_size();
        // the client's shadow is around the window: not in the picture
        const auto all    = view->get_surface_root_node()->get_bounding_box();
        const auto window = view->get_geometry();
        if (!buffer.get_buffer() || (all.width <= 0) || (all.height <= 0))
        {
            return wf::ipc::json_error("no picture of this window");
        }

        const double sx = double(size.width) / all.width, sy = double(size.height) / all.height;
        const int x1 = std::clamp<int>(std::lround((window.x - all.x) * sx), 0, size.width);
        const int y1 = std::clamp<int>(std::lround((window.y - all.y) * sy), 0, size.height);
        const int x2 = std::clamp<int>(std::lround((window.x + window.width - all.x) * sx), x1, size.width);
        const int y2 = std::clamp<int>(std::lround((window.y + window.height - all.y) * sy), y1, size.height);
        const int width = x2 - x1, height = y2 - y1;
        if ((width <= 0) || (height <= 0))
        {
            return wf::ipc::json_error("the window is empty");
        }

        std::vector<uint8_t> pixels(size_t(width) * height * 4);
        const wlr_texture_read_pixels_options options = {
            .data    = pixels.data(),
            .format  = DRM_FORMAT_ARGB8888,
            .stride  = uint32_t(width * 4),
            .dst_x   = 0,
            .dst_y   = 0,
            .src_box = {x1, y1, width, height},
        };
        auto texture = buffer.get_texture();
        if (!texture || !wlr_texture_read_pixels(texture, &options))
        {
            return wf::ipc::json_error("cannot read the pixels of this window");
        }

        if (!write_new(path, pixels))
        {
            return wf::ipc::json_error("cannot write " + path);
        }

        auto reply = wf::ipc::json_ok();
        reply["width"]  = width;
        reply["height"] = height;
        return reply;
    };

  public:
    void init() override
    {
        ipc_repo->register_method("splash-capture/window", ipc_window);
    }

    void fini() override
    {
        ipc_repo->unregister_method("splash-capture/window");
    }
};
}

DECLARE_WAYFIRE_PLUGIN(splash::splash_capture_t);
