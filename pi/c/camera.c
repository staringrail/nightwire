/* Feeds live JPEG frames to the USB webcam, using the uvcgadget library for the
 * USB camera protocol. Rust supplies the frames through rl_next_frame(). */
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>
#include <linux/videodev2.h>

#include "configfs.h"
#include "events.h"
#include "stream.h"
#include "video-buffers.h"
#include "video-source.h"

/* Copies the next frame to dst and returns its size. Waits up to wait_ms for a new one. */
extern unsigned int rl_next_frame(void *dst, unsigned int cap, unsigned int wait_ms);
extern void rl_camera_active(int on);

static bool streaming;
static const char *video_path;

/* The USB driver cuts every frame into (frame time / 0.125 ms) packets, and
 * assumes 15 fps = 534 packets unless told otherwise. The Pi 4 needs about
 * 0.375 ms per packet however full it is, so many small packets are slow (134
 * of them gave exactly 20 fps). A frame time of 4 ms means 32 packets; bigger
 * frames then use as many completely full packets as they need. */
static void set_frame_time(void)
{
	struct v4l2_streamparm p;
	int fd = open(video_path, O_RDWR | O_NONBLOCK);

	memset(&p, 0, sizeof p);
	p.type = V4L2_BUF_TYPE_VIDEO_OUTPUT;
	p.parm.output.timeperframe.numerator = 1;
	p.parm.output.timeperframe.denominator = 250;
	if (fd < 0 || ioctl(fd, VIDIOC_S_PARM, &p) < 0)
		fprintf(stderr, "camera: could not set the frame time (%s); video may be limited to 15 fps\n",
			strerror(errno));
	else
		printf("camera: USB set to full-size packets\n");
	if (fd >= 0)
		close(fd);
}

static void src_destroy(struct video_source *s) { (void)s; }
static int src_set_format(struct video_source *s, struct v4l2_pix_format *fmt)
{
	(void)s;
	return fmt->pixelformat == V4L2_PIX_FMT_MJPEG ? 0 : -EINVAL;
}
static int src_set_frame_rate(struct video_source *s, unsigned int fps)
{
	(void)s; (void)fps;
	return 0;
}
static int src_free_buffers(struct video_source *s) { (void)s; return 0; }
static int src_stream_on(struct video_source *s)
{
	(void)s;
	streaming = true;
	set_frame_time(); /* just before the driver plans its transfers */
	rl_camera_active(1);
	return 0;
}
static int src_stream_off(struct video_source *s)
{
	(void)s;
	streaming = false;
	rl_camera_active(0);
	return 0;
}
static void src_fill_buffer(struct video_source *s, struct video_buffer *buf)
{
	(void)s;
	/* Before streaming starts the queue is filled at once; after that each
	 * buffer waits for a fresh frame, so nothing old piles up. */
	buf->bytesused = rl_next_frame(buf->mem, buf->size, streaming ? 100 : 0);
}

static const struct video_source_ops ops = {
	.destroy = src_destroy,
	.set_format = src_set_format,
	.set_frame_rate = src_set_frame_rate,
	.free_buffers = src_free_buffers,
	.stream_on = src_stream_on,
	.stream_off = src_stream_off,
	.fill_buffer = src_fill_buffer,
};

/* Runs until something breaks. Returns non-zero so the service restarts. */
int rl_camera_run(const char *function)
{
	struct uvc_function_config *fc;
	struct uvc_stream *stream;
	struct events events;
	struct video_source src;

	setvbuf(stdout, NULL, _IOLBF, 0);
	fc = configfs_parse_uvc_function(function);
	if (!fc) {
		fprintf(stderr, "camera: USB webcam '%s' is not set up\n", function);
		return 1;
	}
	video_path = fc->video;
	set_frame_time();
	memset(&src, 0, sizeof src);
	src.ops = &ops;
#ifdef HAVE_SOURCE_TYPE
	src.type = VIDEO_SOURCE_STATIC;
#endif
	events_init(&events);
	src.events = &events;
	stream = uvc_stream_new(fc->video);
	if (!stream) {
		fprintf(stderr, "camera: could not open the USB webcam\n");
		return 1;
	}
	uvc_stream_set_event_handler(stream, &events);
	uvc_stream_set_video_source(stream, &src);
	uvc_stream_init_uvc(stream, fc);
	events_loop(&events);
	fprintf(stderr, "camera: stopped unexpectedly\n");
	return 1;
}
