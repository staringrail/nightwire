/* Thin wrapper around ALSA, plus two system calls Rust's standard library lacks. */
#include <alsa/asoundlib.h>
#include <errno.h>
#include <sched.h>
#include <sys/socket.h>

int rl_audio_open(void **out, const char *dev, unsigned int rate,
		  unsigned int period, unsigned int buffer)
{
	snd_pcm_t *pcm;
	snd_pcm_hw_params_t *hw;
	snd_pcm_sw_params_t *sw;
	snd_pcm_uframes_t p = period, b = buffer;
	int e = snd_pcm_open(&pcm, dev, SND_PCM_STREAM_PLAYBACK, SND_PCM_NONBLOCK);

	if (e < 0)
		return e;
	snd_pcm_hw_params_alloca(&hw);
	snd_pcm_sw_params_alloca(&sw);
	if ((e = snd_pcm_hw_params_any(pcm, hw)) < 0 ||
	    (e = snd_pcm_hw_params_set_access(pcm, hw, SND_PCM_ACCESS_RW_INTERLEAVED)) < 0 ||
	    (e = snd_pcm_hw_params_set_format(pcm, hw, SND_PCM_FORMAT_S16)) < 0 ||
	    (e = snd_pcm_hw_params_set_channels(pcm, hw, 1)) < 0 ||
	    (e = snd_pcm_hw_params_set_rate(pcm, hw, rate, 0)) < 0 ||
	    (e = snd_pcm_hw_params_set_period_size_near(pcm, hw, &p, NULL)) < 0 ||
	    (e = snd_pcm_hw_params_set_buffer_size_near(pcm, hw, &b)) < 0 ||
	    (e = snd_pcm_hw_params(pcm, hw)) < 0 ||
	    (e = snd_pcm_sw_params_current(pcm, sw)) < 0 ||
	    (e = snd_pcm_sw_params_set_start_threshold(pcm, sw, b)) < 0 ||
	    (e = snd_pcm_sw_params_set_avail_min(pcm, sw, period)) < 0 ||
	    (e = snd_pcm_sw_params(pcm, sw)) < 0) {
		snd_pcm_close(pcm);
		return e;
	}
	fprintf(stderr, "audio: USB mic open, %u Hz, buffer %.1f ms\n", rate, b * 1000.0 / rate);
	*out = pcm;
	return 0;
}

/* 1 = room for a block, 0 = the computer is not listening, <0 = error */
int rl_audio_wait(void *pcm, int ms)
{
	int e = snd_pcm_wait(pcm, ms);

	return e < 0 ? snd_pcm_recover(pcm, e, 1) : e;
}

/* Frames written, 0 if there was no room, <0 = error that needs a reopen */
long rl_audio_write(void *pcm, const short *data, unsigned long frames)
{
	long n = snd_pcm_writei(pcm, data, frames);

	if (n == -EAGAIN)
		return 0;
	return n < 0 ? snd_pcm_recover(pcm, n, 1) : n;
}

void rl_audio_close(void *pcm) { snd_pcm_close(pcm); }
const char *rl_audio_error(int e) { return snd_strerror(e); }

/* Audio must not wait behind other work on the Pi. */
int rl_realtime(int priority)
{
	struct sched_param p = { .sched_priority = priority };

	return sched_setscheduler(0, SCHED_FIFO, &p);
}

/* A video frame arrives as ~100 packets at once: give the socket room. */
void rl_big_receive_buffer(int fd, int bytes)
{
	if (setsockopt(fd, SOL_SOCKET, SO_RCVBUFFORCE, &bytes, sizeof bytes) < 0)
		setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &bytes, sizeof bytes);
}
