<?php // array union, operand errors, float formatting.
var_dump([1]+[2,3]); var_dump(['a'=>1,'b'=>2]+['b'=>3,'c'=>[4]]); $a=[1]; $a+=[5,6]; echo implode(',',$a),"\n";
$z=[1]; foreach([fn()=>$z+1,fn()=>1+$z,fn()=>$z-$z,fn()=>$z*2,fn()=>null+$z] as $f){ try{ $f(); echo "BAD\n"; }catch(TypeError $e){ echo $e->getMessage(),"\n"; } }
echo 0.1+0.2,' ',1/3,' ',1e13,' ',1e14,' ',1e15,' ',1e100,' ',-0.0,' ',1.5e-7,' ',100000.0,' ',2.50,' ',123456789012345678.0,' ',0.1+0.7,"\n";
var_dump(0.1+0.2,1e14,1e15,1e17,1e-5,-0.0,1.0,1/3); echo json_encode([0.1+0.2,1e22,10.0,1e-7,0.1]),"\n"; echo (0.1+0.7)*10,' ',"x",1.0,' ',"r","\n"; print_r([1.0,0.1+0.2]);
