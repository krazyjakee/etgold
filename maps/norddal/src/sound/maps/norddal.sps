// A quiet valley wind stays audible on the long stretches between landmarks.
speakerScript {
    speakerDef {
        noise "sound/norddal/polar.wav"
        looped "on"
        broadcast "global"
        volume 52
    }

    // Exposed spans and the high lookout catch stronger gusts.
    speakerDef {
        noise "sound/norddal/wind.wav"
        origin 0 288 1832
        looped "on"
        volume 82
        range 3800
    }
    speakerDef {
        noise "sound/norddal/wind.wav"
        origin 6656 7424 2560
        looped "on"
        volume 82
        range 2400
    }
    speakerDef {
        noise "sound/norddal/girder.wav"
        origin -1728 -144 1584
        wait 26000
        random 11000
        volume 46
    }
    speakerDef {
        noise "sound/norddal/girder.wav"
        origin 2016 184 1576
        wait 34000
        random 15000
        volume 42
    }

    // The woods near each starting area, the mountain bend and the camp.
    speakerDef {
        noise "sound/norddal/canopy.wav"
        origin -9100 2020 1810
        looped "on"
        volume 88
        range 3200
    }
    speakerDef {
        noise "sound/norddal/canopy.wav"
        origin 23552 -10112 2016
        looped "on"
        volume 84
        range 3100
    }
    speakerDef {
        noise "sound/norddal/canopy.wav"
        origin 10752 -3328 1984
        looped "on"
        volume 78
        range 3400
    }
    speakerDef {
        noise "sound/norddal/canopy.wav"
        origin 7936 -9920 818
        looped "on"
        volume 86
        range 2300
    }

    // Meltwater under the arch and intermittent fractures in the ice.
    speakerDef {
        noise "sound/norddal/melt.wav"
        origin 3200 -2240 695
        looped "on"
        volume 110
        range 1480
    }
    speakerDef {
        noise "sound/norddal/ice.wav"
        origin 3570 -2780 842
        wait 27500
        random 12000
        volume 41
    }
    speakerDef {
        noise "sound/norddal/ice.wav"
        origin -128 160 8
        wait 33500
        random 13500
        volume 44
    }
    speakerDef {
        noise "sound/norddal/ice.wav"
        origin -420 6620 66
        wait 30500
        random 11600
        volume 41
    }
}
