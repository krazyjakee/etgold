// Reference Outpost ambient speaker script (W:ET speakerScript format).
// Packaged as sound/maps/reference_outpost.sps and validated by etgold-modkit.
speakerScript
{
	speakerDef {
		noise "sound/ref_outpost/wind_amb.wav"
		origin 0.0 0.0 160.0
		looped "on"
		broadcast "global"
		volume 72
		range 1250
	}

	speakerDef {
		noise "sound/ref_outpost/creek_amb.wav"
		origin 0.0 -512.0 24.0
		looped "on"
		broadcast "nopvs"
		volume 160
		range 1400
	}

	speakerDef {
		noise "sound/ref_outpost/radio_hum.wav"
		origin -224.0 256.0 96.0
		looped "no"
		broadcast "nopvs"
		wait 8000
		random 4000
		volume 96
		range 900
	}
}
